//! Artifact module planning: recipes, consumer linkage, prepared text-artifact builds, and the module planner.

use super::*;

/// The resolved non-member native call-out targets of a recursion SCC
/// (`entry-label -> FuncId + exact context ordinal`) plus the owned compiled
/// callees whose bindings and code must outlive the calling body.
#[derive(Debug, Clone, Copy)]
pub(super) struct NativeCalleeEdge {
    pub(super) func_id: FuncId,
    pub(super) context_ordinal: usize,
}

pub(super) type NativeMap = HashMap<u32, NativeCalleeEdge>;

/// One value-only definition in the canonical per-module artifact graph.
///
/// `local_contexts` is the dense context-ordinal projection for direct local
/// callees. It names stable definition identities, never Cranelift `FuncId`s or
/// live JIT bindings. Catalog classification is deliberately separate from the
/// definition role: internal bodies and callable entries can share the same
/// symbol vocabulary without sharing link-retention policy.
///
/// `recipe` is the graph authority for later object emission. It records the
/// selected emission family and canonical SCC member/body relationships so an
/// object adapter never has to recover them from a role or rerun recursion
/// analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
pub(super) enum ArtifactCallConvention {
    /// Use the target ISA's default calling convention (`main_sig(..., None)`).
    Standard,
    /// Use Cranelift's tail-call ABI (`main_sig(..., Some(CallConv::Tail))`).
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
pub(super) enum ArtifactEmissionRecipe {
    #[cfg(feature = "canonical-run-jit")]
    CanonicalRunEntry {
        entry_label: u32,
    },
    #[cfg(feature = "scoped-transaction-jit")]
    TransactionEntry {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    #[cfg(feature = "scoped-transaction-jit")]
    TransactionBody {
        entry_label: u32,
        thunk: NativeFunctionIdentity,
    },
    #[cfg(feature = "scoped-transaction-jit")]
    TransactionThunk {
        entry_label: u32,
    },
    TermEntry {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    TermBody {
        entry_label: u32,
        thunk: NativeFunctionIdentity,
    },
    TermThunk {
        entry_label: u32,
    },
    IntegerBody {
        members: Vec<u32>,
        selected_entry: u32,
    },
    IntegerEntryWrapper {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    Ordinary {
        entry_label: u32,
    },
    ListFilterRemNeZero {
        entry_label: u32,
        cost_pack: u64,
    },
    RecursionBody {
        members: Vec<u32>,
        selected_entry: u32,
        calling_convention: ArtifactCallConvention,
    },
    TailEntryWrapper {
        body: NativeFunctionIdentity,
    },
    FusedCall {
        members: Vec<u32>,
        selected_entry: u32,
    },
    FusedSharedBody {
        members: Vec<u32>,
    },
    FusedEntryWrapper {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    FusedTail {
        members: Vec<u32>,
        selected_entry: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
pub(super) struct ArtifactDefinitionPlan {
    pub(super) identity: NativeFunctionIdentity,
    pub(super) symbol: String,
    pub(super) catalog_entry: bool,
    pub(super) local_contexts: Vec<NativeFunctionIdentity>,
    pub(super) recipe: ArtifactEmissionRecipe,
}

/// Exact persistent identity retained by a production artifact plan.
///
/// Digest-only construction exists solely for focused synthetic graph tests;
/// the variant does not exist in a non-test build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ArtifactPlanKey {
    Persistent(Box<PersistentArtifactKey>),
    #[cfg(test)]
    TestDigest(ArtifactKeyDigest),
}

impl ArtifactPlanKey {
    pub(super) fn digest(&self) -> ArtifactKeyDigest {
        match self {
            Self::Persistent(key) => key.digest(),
            #[cfg(test)]
            Self::TestDigest(digest) => *digest,
        }
    }
}

/// Why a module cannot produce a persistent artifact definition plan.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum ArtifactPlanError {
    /// The module has no complete raw BEAM representation to key.
    #[error("synthetic modules cannot produce persistent native artifacts")]
    SyntheticSource,
    /// The key names different complete BEAM bytes than the lowered module.
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch { module: [u8; 32], key: [u8; 32] },
}

/// Canonical closed native definition graph for one exact BEAM module.
///
/// The graph is build-time planning only. It contains no object backend,
/// manifest, runtime registration, executable pointer, or context layout. Its
/// fixed lowering policy is the persistent counterpart of the live JIT's
/// benchmark-tunable policy.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
pub(super) struct ArtifactModulePlan {
    pub(super) artifact_key: ArtifactPlanKey,
    pub(super) definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    pub(super) rejected_entries: BTreeSet<u32>,
    pub(super) rejection_provenance: BTreeMap<u32, StaticEntryRejection>,
    pub(super) catalog_identities: BTreeMap<u32, NativeFunctionIdentity>,
}

/// Linkage selected by the private object-consumer adapter.
///
/// This is intentionally not persistent manifest or native-ABI vocabulary.
/// Catalog entries must remain externally referenceable by the catalog object;
/// implementation bodies remain object-local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum ArtifactConsumerLinkage {
    CatalogEntry,
    InternalBody,
}

impl ArtifactConsumerLinkage {
    fn cranelift(self) -> Linkage {
        match self {
            Self::CatalogEntry => Linkage::Export,
            Self::InternalBody => Linkage::Local,
        }
    }
}

/// One deterministic context-table binding required by an artifact definition.
///
/// The ordinal is a portable value used while constructing that definition's
/// private code context. The Cranelift `FuncId` is resolved later inside one
/// emitter-owned arena and can never escape into this projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct ArtifactLocalBinding {
    pub(super) ordinal: u32,
    pub(super) target: NativeFunctionIdentity,
}

/// Minimum value-only input consumed by an object-module adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct ArtifactConsumerDefinition {
    pub(super) identity: NativeFunctionIdentity,
    pub(super) symbol: String,
    pub(super) linkage: ArtifactConsumerLinkage,
    pub(super) calling_convention: ArtifactCallConvention,
    pub(super) local_bindings: Vec<ArtifactLocalBinding>,
    pub(super) recipe: ArtifactEmissionRecipe,
}

/// Closed, deterministic object-consumer projection for one module artifact.
///
/// This remains private to the Cranelift adapter. It deliberately exposes no
/// JIT context layout, live address, backend identifier, or runtime ownership
/// as a durable AOT contract.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct ArtifactConsumerPlan {
    pub(super) artifact_key: ArtifactPlanKey,
    pub(super) definitions: BTreeMap<NativeFunctionIdentity, ArtifactConsumerDefinition>,
    pub(super) rejected_entries: BTreeSet<u32>,
}

/// Complete persistent identity used to join equivalent prepared builds.
///
/// This is private build-time vocabulary. It contains no VM identity, store
/// identity, map provenance, executable address, binding, or publication
/// authority.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PreparedTextArtifactIdentity {
    pub(super) canonical_key: Box<[u8]>,
    pub(super) definitions: Box<[ArtifactConsumerDefinition]>,
    pub(super) rejected_entries: Box<[u32]>,
}

/// Whether one byte extent is known before object emission and inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreparedTextArtifactDeclaredBytes {
    Exact(u64),
    UnavailableBeforeObjectInspection,
}

/// Truthful pre-build dimensions for later bounded admission.
///
/// Counts and the canonical identity payload are exact. Cranelift text,
/// material, and sealed-metadata extents do not exist yet and therefore stay
/// typed unavailable rather than receiving a guessed production budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PreparedTextArtifactBuildDeclarations {
    pub(super) artifact_count: u64,
    pub(super) source_entry_count: u64,
    admitted_source_entry_count: u64,
    pub(super) definition_count: u64,
    pub(super) local_binding_count: u64,
    pub(super) recipe_count: u64,
    pub(super) recipe_member_count: u64,
    pub(super) rejected_entry_count: u64,
    pub(super) canonical_key_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) identity_heap_payload_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) object_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) text_mapped_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) material_mapped_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) sealed_metadata_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) retained_requested_bytes: PreparedTextArtifactDeclaredBytes,
    pub(super) transient_build_bytes: PreparedTextArtifactDeclaredBytes,
}

/// One canonical object build prepared before any backend state is created.
///
/// The value is deliberately not `Clone`. Object emission consumes it once,
/// so a later singleflight store can retain the identity and hand the same
/// already-planned consumer to its elected builder without replanning.
#[derive(Debug)]
pub(super) struct PreparedTextArtifactBuild {
    pub(super) identity: PreparedTextArtifactIdentity,
    pub(super) declarations: PreparedTextArtifactBuildDeclarations,
    pub(super) consumer: ArtifactConsumerPlan,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum PreparedTextArtifactBuildError {
    #[cfg(test)]
    #[error("digest-only test plans cannot prepare persistent artifact builds")]
    NonPersistentPlan,
    #[error("prepared artifact identity has an invalid {dimension} declaration")]
    InvalidDeclaration { dimension: &'static str },
    #[error("prepared artifact {dimension} declaration overflows u64")]
    DeclarationOverflow { dimension: &'static str },
    #[error("prepared artifact identity no longer matches its consumer plan")]
    ConsumerClosureMismatch,
    #[error("prepared artifact identity does not match the complete persistent key")]
    PersistentIdentityMismatch,
}

/// A backend-local definition and its resolved context bindings.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct BoundArtifactDefinition {
    pub(super) func_id: FuncId,
    pub(super) signature: Signature,
    linkage: ArtifactConsumerLinkage,
    pub(super) local_bindings: Vec<(u32, NativeFunctionIdentity, FuncId)>,
}

/// Cranelift identifiers owned only for the lifetime of one module emitter.
///
/// The arena declares the whole closed graph before resolving any edge. This
/// is the object-side equivalent of allocating SCC contexts before binding
/// them, without making a transient `FuncId` part of the artifact plan.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct ArtifactModuleBindingArena {
    pub(super) definitions: BTreeMap<NativeFunctionIdentity, BoundArtifactDefinition>,
    pub(super) identities_by_func_id: BTreeMap<FuncId, NativeFunctionIdentity>,
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum ArtifactConsumerError {
    #[error(
        "artifact definition map key {key:?} does not match stored definition identity {definition:?}"
    )]
    DefinitionIdentityMismatch {
        key: NativeFunctionIdentity,
        definition: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} has a non-canonical symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has too many local bindings")]
    TooManyLocalBindings { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} repeats local binding {target:?}")]
    DuplicateLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} references missing local binding {target:?}")]
    UnresolvedLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("Cranelift reused function id {func_id:?} for {first:?} and {second:?}")]
    DuplicateFunctionId {
        func_id: FuncId,
        first: NativeFunctionIdentity,
        second: NativeFunctionIdentity,
    },
    #[error("artifact binding arena does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("completed CLIF for {definition:?} does not have a module-local function identity")]
    UnsupportedDefinitionName { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} has function identity u{namespace}:{index}, expected u0:{expected}"
    )]
    DefinitionNameMismatch {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
        expected: u32,
    },
    #[error("completed CLIF for {definition:?} has the wrong native entry signature")]
    DefinitionSignatureMismatch { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} imports unsupported user namespace {namespace} index {index}"
    )]
    UnsupportedUserNamespace {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
    },
    #[error("completed CLIF for {definition:?} has invalid user-name reference {name_reference}")]
    InvalidUserNameReference {
        definition: NativeFunctionIdentity,
        name_reference: u32,
    },
    #[error(
        "completed CLIF for {definition:?} imports unknown module function id {function_index}"
    )]
    UnknownFunctionImport {
        definition: NativeFunctionIdentity,
        function_index: u32,
    },
    #[error("completed CLIF for {definition:?} imports unbound local function {target:?}")]
    UnboundLocalImport {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports {target:?} with the wrong signature")]
    LocalImportSignatureMismatch {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "completed CLIF for {definition:?} imports {import} with an invalid signature reference"
    )]
    InvalidImportSignature {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error(
        "completed CLIF for {definition:?} has invalid local relocation metadata for {target:?}"
    )]
    InvalidLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports non-allowlisted libcall {libcall}")]
    UnsupportedLibCall {
        definition: NativeFunctionIdentity,
        libcall: LibCall,
    },
    #[error("completed CLIF for {definition:?} imports unsupported symbol {import}")]
    UnsupportedSymbolImport {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error("completed integer CLIF for {definition:?} contains unsupported call {opcode}")]
    UnsupportedIntegerCall {
        definition: NativeFunctionIdentity,
        opcode: cranelift_codegen::ir::Opcode,
    },
    #[error("completed integer machine-child proof differs for {definition:?}")]
    IntegerMachineChildProof { definition: NativeFunctionIdentity },
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlan {
    pub(super) fn new(
        module: &DreamModule,
        key: &PersistentArtifactKey,
        bif_table: &BifTable,
    ) -> Result<Self, ArtifactPlanError> {
        match module.metadata.source_identity {
            dreamvm_ir::BeamSourceIdentity::Synthetic => {
                return Err(ArtifactPlanError::SyntheticSource);
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(module_source)
                if module_source != key.beam() =>
            {
                return Err(ArtifactPlanError::SourceMismatch {
                    module: module_source.into_bytes(),
                    key: key.beam().into_bytes(),
                });
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(_) => {}
        }
        let roots = module.functions.iter().map(|function| function.entry.0);
        Ok(Self::build(
            module,
            ArtifactPlanKey::Persistent(Box::new(key.clone())),
            bif_table,
            roots,
        ))
    }

    #[cfg(test)]
    pub(super) fn from_roots(
        module: &DreamModule,
        artifact: ArtifactKeyDigest,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        Self::build(
            module,
            ArtifactPlanKey::TestDigest(artifact),
            bif_table,
            roots,
        )
    }

    fn build(
        module: &DreamModule,
        artifact_key: ArtifactPlanKey,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        let artifact = artifact_key.digest();
        let mut planner = ArtifactModulePlanner {
            module,
            artifact,
            bif_table,
            definitions: BTreeMap::new(),
            rejected_entries: BTreeSet::new(),
            rejection_provenance: BTreeMap::new(),
            visiting_entries: BTreeSet::new(),
            catalog_identities: BTreeMap::new(),
        };
        let canonical_roots: BTreeSet<u32> = roots.into_iter().collect();
        for &root in &canonical_roots {
            planner.plan_entry(root);
        }
        planner.validate_contexts();
        assert_eq!(
            planner.rejected_entries,
            planner
                .rejection_provenance
                .keys()
                .copied()
                .collect::<BTreeSet<_>>(),
            "every rejected artifact entry must retain typed provenance"
        );
        for root in canonical_roots {
            let admitted = planner.catalog_identities.contains_key(&root);
            let rejected = planner.rejected_entries.contains(&root);
            assert_ne!(
                admitted, rejected,
                "every artifact source root must be admitted or rejected exactly once"
            );
        }
        Self {
            artifact_key,
            definitions: planner.definitions,
            rejected_entries: planner.rejected_entries,
            rejection_provenance: planner.rejection_provenance,
            catalog_identities: planner.catalog_identities,
        }
    }
}

impl ArtifactEmissionRecipe {
    fn calling_convention(&self) -> ArtifactCallConvention {
        match self {
            #[cfg(feature = "canonical-run-jit")]
            Self::CanonicalRunEntry { .. } => ArtifactCallConvention::Standard,
            Self::RecursionBody {
                calling_convention, ..
            } => *calling_convention,
            #[cfg(feature = "scoped-transaction-jit")]
            Self::TransactionEntry { .. }
            | Self::TransactionBody { .. }
            | Self::TransactionThunk { .. } => ArtifactCallConvention::Standard,
            Self::TermEntry { .. }
            | Self::TermBody { .. }
            | Self::TermThunk { .. }
            | Self::IntegerBody { .. }
            | Self::IntegerEntryWrapper { .. }
            | Self::Ordinary { .. }
            | Self::ListFilterRemNeZero { .. }
            | Self::TailEntryWrapper { .. }
            | Self::FusedCall { .. }
            | Self::FusedSharedBody { .. }
            | Self::FusedEntryWrapper { .. }
            | Self::FusedTail { .. } => ArtifactCallConvention::Standard,
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactConsumerPlan {
    pub(super) fn from_plan(plan: &ArtifactModulePlan) -> Result<Self, ArtifactConsumerError> {
        let artifact = plan.artifact_key.digest();
        let mut definitions = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            if definition.identity != identity {
                return Err(ArtifactConsumerError::DefinitionIdentityMismatch {
                    key: identity,
                    definition: definition.identity,
                });
            }
            let canonical_symbol = ArtifactFunctionSymbol::new(artifact, identity).linker_name();
            if definition.symbol != canonical_symbol {
                return Err(ArtifactConsumerError::NonCanonicalSymbol {
                    definition: identity,
                });
            }

            let mut seen_targets = BTreeSet::new();
            let mut local_bindings = Vec::with_capacity(definition.local_contexts.len());
            for (index, &target) in definition.local_contexts.iter().enumerate() {
                if !plan.definitions.contains_key(&target) {
                    return Err(ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                if !seen_targets.insert(target) {
                    return Err(ArtifactConsumerError::DuplicateLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                let ordinal = u32::try_from(index).map_err(|_| {
                    ArtifactConsumerError::TooManyLocalBindings {
                        definition: identity,
                    }
                })?;
                local_bindings.push(ArtifactLocalBinding { ordinal, target });
            }

            definitions.insert(
                identity,
                ArtifactConsumerDefinition {
                    identity,
                    symbol: canonical_symbol,
                    linkage: if definition.catalog_entry {
                        ArtifactConsumerLinkage::CatalogEntry
                    } else {
                        ArtifactConsumerLinkage::InternalBody
                    },
                    calling_convention: definition.recipe.calling_convention(),
                    local_bindings,
                    recipe: definition.recipe.clone(),
                },
            );
        }

        Ok(Self {
            artifact_key: plan.artifact_key.clone(),
            definitions,
            rejected_entries: plan.rejected_entries.clone(),
        })
    }
}

impl PreparedTextArtifactIdentity {
    fn from_consumer(consumer: &ArtifactConsumerPlan, canonical_key: Vec<u8>) -> Self {
        Self {
            canonical_key: canonical_key.into_boxed_slice(),
            definitions: consumer
                .definitions
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            rejected_entries: consumer
                .rejected_entries
                .iter()
                .copied()
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }
    }

    fn matches_consumer(&self, consumer: &ArtifactConsumerPlan, canonical_key: &[u8]) -> bool {
        self.canonical_key.as_ref() == canonical_key
            && self.definitions.iter().eq(consumer.definitions.values())
            && self.rejected_entries.len() == consumer.rejected_entries.len()
            && self
                .rejected_entries
                .iter()
                .copied()
                .eq(consumer.rejected_entries.iter().copied())
    }
}

impl PreparedTextArtifactBuildDeclarations {
    fn try_from_identity(
        identity: &PreparedTextArtifactIdentity,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        if identity.canonical_key.is_empty() {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "canonical key bytes",
            });
        }
        if identity.definitions.is_empty() {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "definition count",
            });
        }
        if identity
            .definitions
            .windows(2)
            .any(|pair| pair[0].identity >= pair[1].identity)
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "definition order",
            });
        }
        if identity
            .rejected_entries
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "rejected entry order",
            });
        }

        let canonical_key_bytes =
            prepared_usize_as_u64(identity.canonical_key.len(), "canonical key bytes")?;
        let definition_count =
            prepared_usize_as_u64(identity.definitions.len(), "definition count")?;
        let catalog_entry_count = prepared_usize_as_u64(
            identity
                .definitions
                .iter()
                .filter(|definition| definition.linkage == ArtifactConsumerLinkage::CatalogEntry)
                .count(),
            "catalog entry count",
        )?;
        let rejected_entry_count =
            prepared_usize_as_u64(identity.rejected_entries.len(), "rejected entry count")?;
        let source_entry_count = catalog_entry_count
            .checked_add(rejected_entry_count)
            .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                dimension: "source entry count",
            })?;
        let definition_array_bytes = prepared_declared_product(
            definition_count,
            std::mem::size_of::<ArtifactConsumerDefinition>() as u64,
            "definition array bytes",
        )?;
        let rejected_entry_bytes = prepared_declared_product(
            rejected_entry_count,
            std::mem::size_of::<u32>() as u64,
            "rejected entry bytes",
        )?;

        let mut local_binding_count = 0_u64;
        let mut recipe_member_count = 0_u64;
        let mut nested_identity_bytes = 0_u64;
        for definition in &identity.definitions {
            if definition.symbol.is_empty() {
                return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                    dimension: "definition symbol bytes",
                });
            }
            for (index, binding) in definition.local_bindings.iter().enumerate() {
                let expected = u32::try_from(index).map_err(|_| {
                    PreparedTextArtifactBuildError::DeclarationOverflow {
                        dimension: "local binding ordinal",
                    }
                })?;
                if binding.ordinal != expected {
                    return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                        dimension: "local binding ordinal",
                    });
                }
            }
            local_binding_count = local_binding_count
                .checked_add(prepared_usize_as_u64(
                    definition.local_bindings.len(),
                    "local binding count",
                )?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "local binding count",
                })?;
            recipe_member_count = recipe_member_count
                .checked_add(prepared_recipe_member_count(&definition.recipe)?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "recipe member count",
                })?;
            nested_identity_bytes = nested_identity_bytes
                .checked_add(prepared_definition_heap_payload_bytes(definition)?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "nested identity payload bytes",
                })?;
        }

        let identity_heap_payload_bytes = prepared_declared_sum(
            [
                canonical_key_bytes,
                definition_array_bytes,
                rejected_entry_bytes,
                nested_identity_bytes,
            ],
            "identity heap payload bytes",
        )?;

        Ok(Self {
            artifact_count: 1,
            source_entry_count,
            admitted_source_entry_count: catalog_entry_count,
            definition_count,
            local_binding_count,
            recipe_count: definition_count,
            recipe_member_count,
            rejected_entry_count,
            canonical_key_bytes: PreparedTextArtifactDeclaredBytes::Exact(canonical_key_bytes),
            identity_heap_payload_bytes: PreparedTextArtifactDeclaredBytes::Exact(
                identity_heap_payload_bytes,
            ),
            object_bytes: PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            text_mapped_bytes: PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            material_mapped_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            sealed_metadata_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            retained_requested_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            transient_build_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
        })
    }

    pub(super) fn budget_observation(self) -> TextArtifactBudgetDeclarations {
        let declared = |bytes| match bytes {
            PreparedTextArtifactDeclaredBytes::Exact(bytes) => {
                TextArtifactBudgetDeclaredBytes::Exact(bytes)
            }
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection => {
                TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection
            }
        };
        TextArtifactBudgetDeclarations {
            artifact_count: self.artifact_count,
            source_entry_count: self.source_entry_count,
            admitted_source_entry_count: self.admitted_source_entry_count,
            definition_count: self.definition_count,
            rejected_entry_count: self.rejected_entry_count,
            local_binding_count: self.local_binding_count,
            recipe_count: self.recipe_count,
            recipe_member_count: self.recipe_member_count,
            canonical_key_bytes: declared(self.canonical_key_bytes),
            identity_heap_payload_bytes: declared(self.identity_heap_payload_bytes),
            object_bytes: declared(self.object_bytes),
            text_mapped_bytes: declared(self.text_mapped_bytes),
            material_mapped_bytes: declared(self.material_mapped_bytes),
            sealed_metadata_bytes: declared(self.sealed_metadata_bytes),
            retained_requested_bytes: declared(self.retained_requested_bytes),
            transient_build_bytes: declared(self.transient_build_bytes),
        }
    }
}

fn prepared_recipe_members(recipe: &ArtifactEmissionRecipe) -> Option<&Vec<u32>> {
    match recipe {
        #[cfg(feature = "canonical-run-jit")]
        ArtifactEmissionRecipe::CanonicalRunEntry { .. } => None,
        ArtifactEmissionRecipe::IntegerBody { members, .. }
        | ArtifactEmissionRecipe::RecursionBody { members, .. }
        | ArtifactEmissionRecipe::FusedCall { members, .. }
        | ArtifactEmissionRecipe::FusedSharedBody { members }
        | ArtifactEmissionRecipe::FusedTail { members, .. } => Some(members),
        #[cfg(feature = "scoped-transaction-jit")]
        ArtifactEmissionRecipe::TransactionEntry { .. }
        | ArtifactEmissionRecipe::TransactionBody { .. }
        | ArtifactEmissionRecipe::TransactionThunk { .. } => None,
        ArtifactEmissionRecipe::TermEntry { .. }
        | ArtifactEmissionRecipe::TermBody { .. }
        | ArtifactEmissionRecipe::TermThunk { .. }
        | ArtifactEmissionRecipe::IntegerEntryWrapper { .. }
        | ArtifactEmissionRecipe::Ordinary { .. }
        | ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
        | ArtifactEmissionRecipe::TailEntryWrapper { .. }
        | ArtifactEmissionRecipe::FusedEntryWrapper { .. } => None,
    }
}

fn prepared_recipe_member_count(
    recipe: &ArtifactEmissionRecipe,
) -> Result<u64, PreparedTextArtifactBuildError> {
    prepared_usize_as_u64(
        prepared_recipe_members(recipe).map_or(0, Vec::len),
        "recipe member count",
    )
}

fn prepared_definition_heap_payload_bytes(
    definition: &ArtifactConsumerDefinition,
) -> Result<u64, PreparedTextArtifactBuildError> {
    let symbol_bytes = prepared_usize_as_u64(
        definition.symbol.capacity(),
        "definition symbol allocation bytes",
    )?;
    let local_binding_capacity = prepared_usize_as_u64(
        definition.local_bindings.capacity(),
        "definition local binding allocation count",
    )?;
    let local_binding_bytes = prepared_declared_product(
        local_binding_capacity,
        std::mem::size_of::<ArtifactLocalBinding>() as u64,
        "definition local binding allocation bytes",
    )?;
    let recipe_members = prepared_recipe_members(&definition.recipe).map_or(0, Vec::capacity);
    let recipe_member_capacity =
        prepared_usize_as_u64(recipe_members, "recipe member allocation count")?;
    let recipe_member_bytes = prepared_declared_product(
        recipe_member_capacity,
        std::mem::size_of::<u32>() as u64,
        "recipe member allocation bytes",
    )?;
    prepared_declared_sum(
        [symbol_bytes, local_binding_bytes, recipe_member_bytes],
        "definition identity payload bytes",
    )
}

impl PreparedTextArtifactBuild {
    pub(super) fn try_new(
        consumer: ArtifactConsumerPlan,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        let canonical_key = match &consumer.artifact_key {
            ArtifactPlanKey::Persistent(key) => key.canonical_bytes(),
            #[cfg(test)]
            ArtifactPlanKey::TestDigest(_) => {
                return Err(PreparedTextArtifactBuildError::NonPersistentPlan);
            }
        };
        Self::try_new_with_canonical_key(consumer, canonical_key)
    }

    #[cfg(test)]
    pub(super) fn try_new_for_key(
        consumer: ArtifactConsumerPlan,
        key: &PersistentArtifactKey,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        Self::try_new_with_canonical_key(consumer, key.canonical_bytes())
    }

    fn try_new_with_canonical_key(
        consumer: ArtifactConsumerPlan,
        canonical_key: Vec<u8>,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        let identity = PreparedTextArtifactIdentity::from_consumer(&consumer, canonical_key);
        let declarations = PreparedTextArtifactBuildDeclarations::try_from_identity(&identity)?;
        Ok(Self {
            identity,
            declarations,
            consumer,
        })
    }

    pub(super) fn into_persistent_consumer(
        self,
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        let canonical_key = match &self.consumer.artifact_key {
            ArtifactPlanKey::Persistent(key) => key.canonical_bytes(),
            #[cfg(test)]
            ArtifactPlanKey::TestDigest(_) => {
                return Err(PreparedTextArtifactBuildError::NonPersistentPlan);
            }
        };
        self.into_consumer_for_canonical_key(&canonical_key)
    }

    pub(super) fn into_consumer_for_key(
        self,
        key: &PersistentArtifactKey,
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        let canonical_key = key.canonical_bytes();
        self.into_consumer_for_canonical_key(&canonical_key)
    }

    fn into_consumer_for_canonical_key(
        self,
        canonical_key: &[u8],
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        if self.identity.canonical_key.as_ref() != canonical_key {
            return Err(PreparedTextArtifactBuildError::PersistentIdentityMismatch);
        }
        if !self
            .identity
            .matches_consumer(&self.consumer, canonical_key)
        {
            return Err(PreparedTextArtifactBuildError::ConsumerClosureMismatch);
        }
        if PreparedTextArtifactBuildDeclarations::try_from_identity(&self.identity)?
            != self.declarations
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "prepared build dimensions",
            });
        }
        Ok(self.consumer)
    }
}

fn prepared_usize_as_u64(
    value: usize,
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    u64::try_from(value)
        .map_err(|_| PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
}

pub(super) fn prepared_declared_product(
    count: u64,
    width: u64,
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    count
        .checked_mul(width)
        .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
}

pub(super) fn prepared_declared_sum<const N: usize>(
    values: [u64; N],
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    values.into_iter().try_fold(0_u64, |total, value| {
        total
            .checked_add(value)
            .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
    })
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactModuleBindingArena {
    /// Declare the complete graph, then resolve every context-table edge.
    ///
    /// A declaration error can leave `module_backend` partially populated, so
    /// callers must discard that backend instead of trying to emit a subset.
    pub(super) fn declare(
        module_backend: &mut impl Module,
        plan: &ArtifactConsumerPlan,
    ) -> Result<Self, ArtifactConsumerError> {
        let mut definitions = BTreeMap::new();
        let mut identities_by_func_id = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            let call_conv = match definition.calling_convention {
                ArtifactCallConvention::Standard => None,
                ArtifactCallConvention::Tail => Some(CallConv::Tail),
            };
            let linkage = definition.linkage.cranelift();
            let signature = match &definition.recipe {
                #[cfg(feature = "canonical-run-jit")]
                ArtifactEmissionRecipe::CanonicalRunEntry { .. } => {
                    let mut signature = module_backend.make_signature();
                    signature.call_conv = CallConv::SystemV;
                    signature.params.extend([
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I32),
                    ]);
                    signature.returns.push(AbiParam::new(I32));
                    signature
                }
                #[cfg(feature = "scoped-transaction-jit")]
                ArtifactEmissionRecipe::TransactionEntry { .. }
                | ArtifactEmissionRecipe::TransactionBody { .. }
                | ArtifactEmissionRecipe::TransactionThunk { .. } => {
                    let mut signature = module_backend.make_signature();
                    signature.call_conv = CallConv::SystemV;
                    let (pointers, scalars) = match definition.recipe {
                        ArtifactEmissionRecipe::TransactionEntry { .. } => (3, 0),
                        ArtifactEmissionRecipe::TransactionBody { .. }
                        | ArtifactEmissionRecipe::TransactionThunk { .. } => (4, 1),
                        _ => unreachable!(),
                    };
                    signature
                        .params
                        .extend((0..pointers).map(|_| AbiParam::new(I64)));
                    signature
                        .params
                        .extend((0..scalars).map(|_| AbiParam::new(I32)));
                    signature.returns.push(AbiParam::new(I32));
                    signature
                }
                ArtifactEmissionRecipe::TermEntry { .. }
                | ArtifactEmissionRecipe::TermBody { .. }
                | ArtifactEmissionRecipe::TermThunk { .. } => {
                    let mut signature = module_backend.make_signature();
                    signature.call_conv = CallConv::SystemV;
                    let (pointers, scalars) = match definition.recipe {
                        ArtifactEmissionRecipe::TermEntry { .. } => (3, 0),
                        ArtifactEmissionRecipe::TermBody { .. } => (4, 1),
                        ArtifactEmissionRecipe::TermThunk { .. } => (4, 3),
                        _ => unreachable!(),
                    };
                    signature
                        .params
                        .extend((0..pointers).map(|_| AbiParam::new(I64)));
                    signature
                        .params
                        .extend((0..scalars).map(|_| AbiParam::new(I32)));
                    signature.returns.push(AbiParam::new(I32));
                    signature
                }
                ArtifactEmissionRecipe::IntegerBody { .. }
                | ArtifactEmissionRecipe::IntegerEntryWrapper { .. } => {
                    let mut signature = module_backend.make_signature();
                    signature.call_conv = CallConv::SystemV;
                    let arguments = if matches!(
                        definition.recipe,
                        ArtifactEmissionRecipe::IntegerBody { .. }
                    ) {
                        crate::execution_word_lowering::entry_adapter::INTEGER_BODY_ARGUMENTS
                    } else {
                        3
                    };
                    signature
                        .params
                        .extend((0..arguments).map(|_| AbiParam::new(I64)));
                    signature.returns.push(AbiParam::new(I32));
                    signature
                }
                _ => main_sig(module_backend, call_conv),
            };
            let func_id =
                module_backend.declare_function(&definition.symbol, linkage, &signature)?;
            if let Some(first) = identities_by_func_id.insert(func_id, identity) {
                return Err(ArtifactConsumerError::DuplicateFunctionId {
                    func_id,
                    first,
                    second: identity,
                });
            }
            definitions.insert(
                identity,
                BoundArtifactDefinition {
                    func_id,
                    signature,
                    linkage: definition.linkage,
                    local_bindings: Vec::with_capacity(definition.local_bindings.len()),
                },
            );
        }

        for (&identity, definition) in &plan.definitions {
            let mut resolved = Vec::with_capacity(definition.local_bindings.len());
            for binding in &definition.local_bindings {
                let target = definitions.get(&binding.target).ok_or(
                    ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target: binding.target,
                    },
                )?;
                resolved.push((binding.ordinal, binding.target, target.func_id));
            }
            definitions
                .get_mut(&identity)
                .expect("all definitions were declared above")
                .local_bindings = resolved;
        }

        Ok(Self {
            definitions,
            identities_by_func_id,
        })
    }

    /// Reject every completed-CLIF import outside the closed local graph.
    ///
    /// Runtime helpers are table-loaded `call_indirect` operations and
    /// therefore do not appear here. The initial object consumer has an empty
    /// libcall allowlist: any backend libcall or other symbol class fails
    /// closed until it is deliberately reviewed and represented in a manifest.
    pub(super) fn validate_completed_clif(
        &self,
        definition: NativeFunctionIdentity,
        function: &Function,
    ) -> Result<(), ArtifactConsumerError> {
        if matches!(
            definition.role(),
            NativeFunctionRole::ExecutionWordIntegerEntry
                | NativeFunctionRole::ExecutionWordIntegerBody
        ) {
            // Inspect the completed instruction inventory, including detached
            // and unreachable instructions. External-symbol closure alone
            // says nothing about an indirect pointer or exception/tail call.
            for index in 0..function.dfg.num_insts() {
                let inst = cranelift_codegen::ir::Inst::from_u32(
                    u32::try_from(index).expect("DFG instruction indices fit their entity type"),
                );
                let opcode = function.dfg.insts[inst].opcode();
                if opcode.is_call() && opcode != cranelift_codegen::ir::Opcode::Call {
                    return Err(ArtifactConsumerError::UnsupportedIntegerCall {
                        definition,
                        opcode,
                    });
                }
            }
        }

        self.validate_completed_clif_imports(definition, function)
    }

    pub(super) fn validate_completed_machine_child_clif(
        &self,
        definition: NativeFunctionIdentity,
        function: &Function,
        proof: &super::integer_machine_child_proof::VerifiedIntegerMachineChildClif,
    ) -> Result<(), ArtifactConsumerError> {
        if !proof.matches(definition, function) {
            return Err(ArtifactConsumerError::IntegerMachineChildProof { definition });
        }
        self.validate_completed_clif_imports(definition, function)
    }

    fn validate_completed_clif_imports(
        &self,
        definition: NativeFunctionIdentity,
        function: &Function,
    ) -> Result<(), ArtifactConsumerError> {
        let bound = self
            .definitions
            .get(&definition)
            .ok_or(ArtifactConsumerError::UnknownDefinition { definition })?;

        let Some(name) = function.name.get_user() else {
            return Err(ArtifactConsumerError::UnsupportedDefinitionName { definition });
        };
        if name.namespace != 0 || name.index != bound.func_id.as_u32() {
            return Err(ArtifactConsumerError::DefinitionNameMismatch {
                definition,
                namespace: name.namespace,
                index: name.index,
                expected: bound.func_id.as_u32(),
            });
        }
        if function.signature != bound.signature {
            return Err(ArtifactConsumerError::DefinitionSignatureMismatch { definition });
        }

        for external in function.dfg.ext_funcs.values() {
            match &external.name {
                ExternalName::User(name_ref) => {
                    let name = function.params.user_named_funcs().get(*name_ref).ok_or(
                        ArtifactConsumerError::InvalidUserNameReference {
                            definition,
                            name_reference: name_ref.as_u32(),
                        },
                    )?;
                    if name.namespace != 0 {
                        return Err(ArtifactConsumerError::UnsupportedUserNamespace {
                            definition,
                            namespace: name.namespace,
                            index: name.index,
                        });
                    }
                    let func_id = FuncId::from_u32(name.index);
                    let target = self.identities_by_func_id.get(&func_id).copied().ok_or(
                        ArtifactConsumerError::UnknownFunctionImport {
                            definition,
                            function_index: name.index,
                        },
                    )?;
                    if !bound
                        .local_bindings
                        .iter()
                        .any(|(_, candidate, _)| *candidate == target)
                    {
                        return Err(ArtifactConsumerError::UnboundLocalImport {
                            definition,
                            target,
                        });
                    }
                    let target_definition = &self.definitions[&target];
                    let import_signature = function
                        .dfg
                        .signatures
                        .get(external.signature)
                        .ok_or_else(|| ArtifactConsumerError::InvalidImportSignature {
                            definition,
                            import: format!("u{}:{}", name.namespace, name.index),
                        })?;
                    if import_signature != &target_definition.signature {
                        return Err(ArtifactConsumerError::LocalImportSignatureMismatch {
                            definition,
                            target,
                        });
                    }
                    if external.patchable
                        || external.colocated != target_definition.linkage.cranelift().is_final()
                    {
                        return Err(ArtifactConsumerError::InvalidLocalRelocation {
                            definition,
                            target,
                        });
                    }
                }
                ExternalName::LibCall(libcall) => {
                    return Err(ArtifactConsumerError::UnsupportedLibCall {
                        definition,
                        libcall: *libcall,
                    });
                }
                ExternalName::TestCase(_) | ExternalName::KnownSymbol(_) => {
                    return Err(ArtifactConsumerError::UnsupportedSymbolImport {
                        definition,
                        import: external.name.display(Some(&function.params)).to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactModulePlanner<'a> {
    module: &'a DreamModule,
    artifact: ArtifactKeyDigest,
    bif_table: &'a BifTable,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    rejected_entries: BTreeSet<u32>,
    rejection_provenance: BTreeMap<u32, StaticEntryRejection>,
    visiting_entries: BTreeSet<u32>,
    catalog_identities: BTreeMap<u32, NativeFunctionIdentity>,
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlanner<'_> {
    fn plan_entry(&mut self, entry_label: u32) -> Option<NativeFunctionIdentity> {
        if self.rejected_entries.contains(&entry_label) {
            return None;
        }
        if let Some(identity) = self.catalog_identities.get(&entry_label) {
            return Some(*identity);
        }
        if !self.visiting_entries.insert(entry_label) {
            return None;
        }

        let Some(function) = self
            .module
            .functions
            .iter()
            .find(|function| function.entry.0 == entry_label)
            .cloned()
        else {
            self.reject(
                entry_label,
                planning_rejection(
                    format!(
                        "local entry label {entry_label} does not resolve to a source function"
                    ),
                    None,
                ),
            );
            return None;
        };

        let (start, end) = function_instruction_range(self.module, &function);
        let instrs = &self.module.instructions[start..end];
        if let Some(plan) = list_filter_rem_ne_zero_plan(&function, instrs, self.bif_table) {
            let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
            self.insert_definition(
                identity,
                true,
                Vec::new(),
                ArtifactEmissionRecipe::ListFilterRemNeZero {
                    entry_label: function.entry.0,
                    cost_pack: plan.cost_pack,
                },
            );
            self.catalog_identities.insert(function.entry.0, identity);
        } else if let Some(mut members) = recursion_scc(self.module, &function, self.bif_table) {
            members.sort_by_key(|member| member.func_ir.entry.0);
            self.plan_scc(&members);
        } else {
            self.plan_ordinary(&function);
        }
        self.visiting_entries.remove(&entry_label);
        self.catalog_identities.get(&entry_label).copied()
    }

    fn plan_ordinary(&mut self, function: &FunctionIr) {
        let (start, end) = function_instruction_range(self.module, function);
        let instrs = &self.module.instructions[start..end];
        if let Some(rejection) = static_external_call_rejection(self.module, instrs, start) {
            self.reject(function.entry.0, rejection);
            return;
        }

        let label_map: HashMap<u32, &FunctionIr> = self
            .module
            .functions
            .iter()
            .map(|candidate| (candidate.entry.0, candidate))
            .collect();
        let fully_inlinable = {
            let mut stack = vec![(function.name, function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &HashSet::new(),
                false,
                false,
                self.bif_table,
            )
            .is_ok()
        };

        let mut local_labels = Vec::new();
        if !fully_inlinable {
            let native = match plan_native_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            ) {
                Ok(native) => native,
                Err(detail) => {
                    self.reject(function.entry.0, admission_rejection(detail, None));
                    return;
                }
            };
            let tails = plan_tail_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                function.entry.0,
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            );
            let targets: HashSet<u32> = native.union(&tails).copied().collect();
            let mut stack = vec![(function.name, function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            if let Err(detail) = region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &targets,
                false,
                false,
                self.bif_table,
            ) {
                self.reject(function.entry.0, admission_rejection(detail, None));
                return;
            }
            local_labels = ordered_local_targets(instrs, &targets);
        }

        let mut local_contexts = Vec::with_capacity(local_labels.len());
        for callee in local_labels {
            let Some(identity) = self.plan_entry(callee) else {
                self.reject(
                    function.entry.0,
                    planning_rejection(
                        format!("required local entry label {callee} was rejected"),
                        Some(callee),
                    ),
                );
                return;
            };
            local_contexts.push(identity);
        }
        let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
        self.insert_definition(
            identity,
            true,
            local_contexts,
            ArtifactEmissionRecipe::Ordinary {
                entry_label: function.entry.0,
            },
        );
        self.catalog_identities.insert(function.entry.0, identity);
    }

    fn plan_scc(&mut self, members: &[SccMember]) {
        let member_entries: Vec<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        debug_assert!(
            member_entries.windows(2).all(|pair| pair[0] < pair[1]),
            "artifact SCC recipes require canonical member order"
        );
        let member_labels: BTreeSet<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        // This mirrors `plan_recursion_call_outs`: only a nonmember `Call`
        // can be a single-shot call-out. `recursion_admit` rejects every
        // nonmember `CallOnly`, so no tail-call edge class reaches this plan.
        let callout_labels: BTreeSet<u32> = members
            .iter()
            .flat_map(|member| {
                let (start, end) = function_instruction_range(self.module, &member.func_ir);
                self.module.instructions[start..end]
                    .iter()
                    .filter_map(|instruction| match instruction {
                        Instruction::Call { label, .. } if !member_labels.contains(&label.0) => {
                            Some(label.0)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let mut callouts = Vec::with_capacity(callout_labels.len());
        for &callout in &callout_labels {
            let Some(callee) = self
                .module
                .functions
                .iter()
                .find(|function| function.entry.0 == callout)
            else {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("recursion call-out label {callout} does not resolve"),
                            Some(callout),
                        ),
                    );
                }
                return;
            };
            if !self.recursion_callout_is_single_shot(callee) {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("recursion call-out label {callout} is not single-shot"),
                            Some(callout),
                        ),
                    );
                }
                return;
            }
            let Some(identity) = self.plan_entry(callout) else {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("required recursion call-out label {callout} was rejected"),
                            Some(callout),
                        ),
                    );
                }
                return;
            };
            callouts.push(identity);
        }

        let tail_return_calls = members.iter().all(|member| member.cache_guarded_x_operands);
        if tail_return_calls && fused_tail_cycle_admitted(self.module, members) {
            for member in members {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                // Fused-tail member jumps select another label inside the
                // same emitted definition context. Only nonmember call-outs
                // consume local-context ordinals.
                self.insert_definition(
                    identity,
                    true,
                    callouts.clone(),
                    ArtifactEmissionRecipe::FusedTail {
                        members: member_entries.clone(),
                        selected_entry: member.func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            }
        } else if !tail_return_calls && fused_non_tail_scc_admitted(self.module, members) {
            if members.len() == 1 {
                let identity = NativeFunctionIdentity::new(
                    members[0].func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                self.insert_definition(
                    identity,
                    true,
                    callouts,
                    ArtifactEmissionRecipe::FusedCall {
                        members: member_entries,
                        selected_entry: members[0].func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            } else {
                let body = canonical_fused_body_identity(members);
                self.insert_definition(
                    body,
                    false,
                    callouts,
                    ArtifactEmissionRecipe::FusedSharedBody {
                        members: member_entries,
                    },
                );
                for member in members {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::FusedEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::FusedEntryWrapper {
                            entry_label: member.func_ir.entry.0,
                            body,
                        },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        } else {
            let body_role = if tail_return_calls {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            let member_bodies: Vec<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, body_role))
                .collect();
            let mut contexts = callouts;
            contexts.extend(member_bodies.iter().copied());
            for body in &member_bodies {
                self.insert_definition(
                    *body,
                    !tail_return_calls,
                    contexts.clone(),
                    ArtifactEmissionRecipe::RecursionBody {
                        members: member_entries.clone(),
                        selected_entry: body.entry_label(),
                        calling_convention: if tail_return_calls {
                            ArtifactCallConvention::Tail
                        } else {
                            ArtifactCallConvention::Standard
                        },
                    },
                );
                if !tail_return_calls {
                    self.catalog_identities.insert(body.entry_label(), *body);
                }
            }
            if tail_return_calls {
                for (member, body) in members.iter().zip(member_bodies) {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::TailEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::TailEntryWrapper { body },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        }

        for &member in &member_labels {
            self.visiting_entries.remove(&member);
        }
    }

    /// Static counterpart of the live JIT's post-compile
    /// `callee_is_single_shot` check. Artifact planning has no executable owner
    /// to inspect, so it applies the same shape constraints before closing a
    /// recursion call-out into the graph.
    fn recursion_callout_is_single_shot(&self, callee: &FunctionIr) -> bool {
        let (start, end) = function_instruction_range(self.module, callee);
        let instrs = &self.module.instructions[start..end];
        if list_filter_rem_ne_zero_plan(callee, instrs, self.bif_table).is_some() {
            return true;
        }
        if instrs.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            )
        }) {
            return false;
        }
        recursion_scc(self.module, callee, self.bif_table).is_none()
            && !has_self_tail_backedge(self.module, callee)
    }

    fn insert_definition(
        &mut self,
        identity: NativeFunctionIdentity,
        catalog_entry: bool,
        local_contexts: Vec<NativeFunctionIdentity>,
        recipe: ArtifactEmissionRecipe,
    ) {
        let definition = ArtifactDefinitionPlan {
            identity,
            symbol: NativeSymbolNamespace(self.artifact).function_name(identity),
            catalog_entry,
            local_contexts,
            recipe,
        };
        if let Some(existing) = self.definitions.get(&identity) {
            assert_eq!(
                existing, &definition,
                "one artifact identity must have one canonical definition"
            );
        } else {
            self.definitions.insert(identity, definition);
        }
    }

    fn reject(&mut self, entry_label: u32, rejection: StaticEntryRejection) {
        self.rejected_entries.insert(entry_label);
        self.rejection_provenance
            .entry(entry_label)
            .or_insert(rejection);
        self.visiting_entries.remove(&entry_label);
    }

    fn validate_contexts(&self) {
        let catalog: BTreeSet<_> = self.catalog_identities.values().copied().collect();
        for definition in self.definitions.values() {
            for context in &definition.local_contexts {
                let target = self
                    .definitions
                    .get(context)
                    .expect("every local context identity must name a closed definition");
                if catalog.contains(context) {
                    assert!(
                        target.catalog_entry,
                        "resolved BEAM callee contexts must name catalog entries"
                    );
                }
            }
        }
    }
}

fn ordered_local_targets(instrs: &[Instruction], targets: &HashSet<u32>) -> Vec<u32> {
    let mut ordered = Vec::with_capacity(targets.len());
    for instruction in instrs {
        let label = match instruction {
            Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
            _ => continue,
        };
        if targets.contains(&label) && !ordered.contains(&label) {
            ordered.push(label);
        }
    }
    let mut missing: Vec<u32> = targets
        .iter()
        .copied()
        .filter(|label| !ordered.contains(label))
        .collect();
    missing.sort_unstable();
    ordered.extend(missing);
    ordered
}
