//! Reconciliation and generation-local binding for retained static artifacts.

// Static bindings are scheduler-thread local. Arc matches the existing
// dispatch ownership graph and is not used to move bindings across threads.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "unsafe-jit")]
use dreamvm_code_server::ActivatedExecutionModule;
#[cfg(feature = "unsafe-jit")]
use dreamvm_ir::ModuleValue;
#[cfg(any(feature = "unsafe-jit", test))]
use dreamvm_ir::{BeamSourceIdentity, DreamModule};
#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::NativeFunctionRole;
#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::RuntimeFingerprintKind;
use dreamvm_native_code::{
    ArtifactKeyDigest, CandidateFallback, Fingerprint, NativeFunctionIdentity, RuntimeIdentity,
    StaticArtifactCandidate, StaticArtifactProvider, StaticArtifactRegistration,
    StaticArtifactValidationError,
};
#[cfg(any(feature = "unsafe-jit", test))]
use dreamvm_term::AtomIndex;
#[cfg(feature = "unsafe-jit")]
use erly_symbols::Atom;

#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::{CodeCtx, NativeTarget};
#[cfg(feature = "unsafe-jit")]
use std::collections::BTreeSet;
#[cfg(feature = "unsafe-jit")]
use std::sync::Arc;

#[cfg(feature = "unsafe-jit")]
use crate::artifact_material::{
    DecodedArtifactMaterial, DecodedArtifactModuleValue, DecodedArtifactOperand,
    StaticArtifactMaterialDecodeError, decode_static_artifact_material,
};
#[cfg(feature = "unsafe-jit")]
use crate::context::{
    CodeBinding, CodeBindingSpec, LocalContextBinding, MaterialBindingError, MaterialOperand,
    MaterialRef, MaterializationStore, PublishedNativeTarget,
};

type LinkedStaticArtifacts = &'static [&'static StaticArtifactRegistration];

struct InstalledStaticArtifacts {
    registrations: LinkedStaticArtifacts,
    provider: StaticArtifactProvider,
}

static LINKED_STATIC_ARTIFACTS: OnceLock<InstalledStaticArtifacts> = OnceLock::new();

/// Install the generated executable's retained static-artifact inventory.
///
/// The descriptors are validated before the process-wide immutable reference
/// is made visible to scheduler-local JIT hooks. Provider admission uses the
/// executable's assembled BIF table, and each hook rechecks the exact table it
/// uses for native lowering before binding.
///
/// # Errors
///
/// Returns a typed structural or duplicate-source error. Reinstalling a
/// different inventory is rejected.
pub fn install_linked_static_artifacts(
    registrations: LinkedStaticArtifacts,
    runtime: RuntimeIdentity,
    bif_table: &BifTable,
) -> Result<(), StaticCatalogInstallError> {
    let provider = current_linked_static_artifact_provider(runtime, bif_table)?;
    StaticArtifactCatalog::reconcile(registrations, &provider)?;
    if let Some(installed) = LINKED_STATIC_ARTIFACTS.get() {
        if std::ptr::eq(installed.registrations, registrations) && installed.provider == provider {
            return Ok(());
        }
        return Err(StaticCatalogInstallError::AlreadyInstalled);
    }
    LINKED_STATIC_ARTIFACTS
        .set(InstalledStaticArtifacts {
            registrations,
            provider,
        })
        .map_err(|_| StaticCatalogInstallError::AlreadyInstalled)
}

fn current_linked_static_artifact_provider(
    mut runtime: RuntimeIdentity,
    bif_table: &BifTable,
) -> Result<StaticArtifactProvider, StaticBifInventoryError> {
    runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
    runtime.bif_abi = static_bif_abi_fingerprint(bif_table)?;
    Ok(crate::compiler::current_static_artifact_provider(runtime))
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn linked_static_artifacts()
-> Option<(LinkedStaticArtifacts, &'static StaticArtifactProvider)> {
    LINKED_STATIC_ARTIFACTS
        .get()
        .map(|installed| (installed.registrations, &installed.provider))
}

/// Fingerprint the exact dense BIF inventory consumed by native lowering.
///
/// The index, MFA, implementation identity, origin, capability, lookup
/// round-trip, trap contract, and wrapper requirement all affect generated
/// code admission.
///
/// # Errors
///
/// Returns the first missing dense table row.
pub fn static_bif_abi_fingerprint(
    table: &BifTable,
) -> Result<Fingerprint, StaticBifInventoryError> {
    table
        .abi_fingerprint()
        .map(|fingerprint| Fingerprint::new(*fingerprint.as_bytes()))
}

/// Why the current executable's BIF inventory cannot be fingerprinted.
pub type StaticBifInventoryError = dreamvm_bif_erlang::BifAbiFingerprintError;

/// Why the generated executable's retained catalog cannot be installed.
#[derive(Debug, thiserror::Error)]
pub enum StaticCatalogInstallError {
    /// The executable's dense BIF provider inventory is incomplete.
    #[error(transparent)]
    BifInventory(#[from] StaticBifInventoryError),
    /// One descriptor failed manifest, entry, or material validation.
    #[error("static artifact {artifact} failed validation: {source}")]
    Validation {
        /// Artifact named by the descriptor.
        artifact: ArtifactKeyDigest,
        /// Exact descriptor validation failure.
        #[source]
        source: StaticArtifactValidationError,
    },
    /// More than one descriptor names the same exact raw BEAM generation.
    #[error("multiple static artifacts name raw BEAM generation {beam}")]
    DuplicateBeam {
        /// Duplicate raw BEAM digest.
        beam: dreamvm_loader::RawBeamSha256,
    },
    /// More than one exact-current descriptor claims one artifact identity.
    #[error("multiple exact-current static registrations name artifact {artifact}")]
    DuplicateArtifact {
        /// Repeated complete persistent-key digest.
        artifact: ArtifactKeyDigest,
    },
    /// A different generated inventory was already installed.
    #[error("a different linked static artifact inventory is already installed")]
    AlreadyInstalled,
}

struct ReconciledArtifact {
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    registration: &'static StaticArtifactRegistration,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    manifest: dreamvm_native_code::ArtifactManifest,
}

/// Validated retained artifacts indexed by exact raw BEAM identity.
pub(crate) struct StaticArtifactCatalog {
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    artifacts: HashMap<dreamvm_loader::RawBeamSha256, ReconciledArtifact>,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    candidate_fallbacks: HashMap<dreamvm_loader::RawBeamSha256, CandidateFallback>,
}

impl StaticArtifactCatalog {
    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn empty() -> Self {
        Self {
            artifacts: HashMap::new(),
            candidate_fallbacks: HashMap::new(),
        }
    }

    pub(crate) fn reconcile(
        registrations: LinkedStaticArtifacts,
        provider: &StaticArtifactProvider,
    ) -> Result<Self, StaticCatalogInstallError> {
        let mut artifacts = HashMap::with_capacity(registrations.len());
        let mut candidate_fallbacks = HashMap::with_capacity(registrations.len());
        let mut exact_artifacts = HashSet::with_capacity(registrations.len());
        for registration in registrations {
            let candidate = registration.classify(provider).map_err(|source| {
                StaticCatalogInstallError::Validation {
                    artifact: registration.artifact(),
                    source,
                }
            })?;
            match candidate {
                StaticArtifactCandidate::Current(validated) => {
                    let beam = validated.manifest().key().beam();
                    let artifact_identity = validated.manifest().artifact();
                    if !exact_artifacts.insert(artifact_identity) {
                        return Err(StaticCatalogInstallError::DuplicateArtifact {
                            artifact: artifact_identity,
                        });
                    }
                    let artifact = ReconciledArtifact {
                        registration,
                        manifest: validated.manifest().clone(),
                    };
                    if artifacts.insert(beam, artifact).is_some() {
                        return Err(StaticCatalogInstallError::DuplicateBeam { beam });
                    }
                    candidate_fallbacks.remove(&beam);
                }
                StaticArtifactCandidate::Fallback { beam, reason } => {
                    if !artifacts.contains_key(&beam) {
                        candidate_fallbacks.entry(beam).or_insert(reason);
                    }
                }
            }
        }
        Ok(Self {
            artifacts,
            candidate_fallbacks,
        })
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn bind_entry(
        &self,
        owner: &Arc<ActivatedExecutionModule>,
        current: Option<&DreamModule>,
        function: &AtomIndex,
        arity: u32,
        bif_table: &BifTable,
        epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
    ) -> StaticEntryAdmission {
        let module = owner.module();
        let beam = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => beam,
            BeamSourceIdentity::Synthetic => return StaticEntryAdmission::Absent,
        };
        let Some(artifact) = self.artifacts.get(&beam) else {
            return self
                .candidate_fallbacks
                .get(&beam)
                .map_or(StaticEntryAdmission::Absent, |reason| {
                    StaticEntryAdmission::CandidateFallback(*reason)
                });
        };
        let current = current.and_then(|module| match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => Some(beam),
            BeamSourceIdentity::Synthetic => None,
        });
        if current != Some(beam) {
            return StaticEntryAdmission::CandidateFallback(CandidateFallback::Generation {
                artifact: beam,
                current,
            });
        }
        let live_bif = match static_bif_abi_fingerprint(bif_table) {
            Ok(fingerprint) => fingerprint,
            Err(StaticBifInventoryError::MissingDenseEntry { index }) => {
                return StaticEntryAdmission::CandidateFallback(
                    CandidateFallback::InvalidBifInventory {
                        missing_index: index,
                    },
                );
            }
        };
        let expected_bif = artifact.manifest.key().dimensions().runtime.bif_abi;
        if expected_bif != live_bif {
            return StaticEntryAdmission::CandidateFallback(
                CandidateFallback::RuntimeFingerprint {
                    kind: RuntimeFingerprintKind::BifAbi,
                    expected: expected_bif,
                    actual: live_bif,
                },
            );
        }
        let Some(function) = module.functions.iter().find(|candidate| {
            candidate.arity == arity && module.atom(candidate.name) == Some(function.atom())
        }) else {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::MissingFunction);
        };
        let mut definitions = artifact.manifest.definitions().iter().filter(|definition| {
            definition.identity().entry_label() == function.entry.0
                && definition.entry_ordinal().is_some()
        });
        let Some(definition) = definitions.next() else {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::NoCatalogEntry);
        };
        if definitions.next().is_some() {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::AmbiguousCatalogEntry);
        }
        let mut published = match definition.identity().role() {
            NativeFunctionRole::Entry => vec![definition.identity()],
            NativeFunctionRole::FusedEntry => {
                let [body] = definition.local_contexts() else {
                    return StaticEntryAdmission::NonNative(
                        StaticEntryFallback::LocalContextGraph {
                            definition: definition.identity(),
                        },
                    );
                };
                if body.role() != NativeFunctionRole::FusedBody {
                    return StaticEntryAdmission::NonNative(
                        StaticEntryFallback::InvalidLocalContext {
                            definition: definition.identity(),
                            target: *body,
                        },
                    );
                }
                artifact
                    .manifest
                    .definitions()
                    .iter()
                    .filter(|candidate| {
                        candidate.identity().role() == NativeFunctionRole::FusedEntry
                            && candidate.local_contexts() == [*body]
                            && candidate.entry_ordinal().is_some()
                    })
                    .map(|candidate| candidate.identity())
                    .collect()
            }
            _ => {
                return StaticEntryAdmission::NonNative(StaticEntryFallback::UnsupportedRole {
                    definition: definition.identity(),
                });
            }
        };
        if let Some(root) = published
            .iter()
            .position(|identity| *identity == definition.identity())
        {
            published.swap(0, root);
        }
        let closure = match definition_closure(artifact, published.iter().copied()) {
            Ok(closure) => closure,
            Err(reason) => return StaticEntryAdmission::NonNative(reason),
        };
        let recursive = match definition.identity().role() {
            NativeFunctionRole::Entry => {
                let members = recursive_members(artifact, definition.identity(), &closure);
                let recursive = members.len() > 1
                    || definition.local_contexts().contains(&definition.identity());
                if recursive {
                    published = members;
                    if let Some(root) = published
                        .iter()
                        .position(|identity| *identity == definition.identity())
                    {
                        published.swap(0, root);
                    }
                }
                recursive
            }
            NativeFunctionRole::FusedEntry => published.len() > 1,
            _ => unreachable!("unsupported roles returned before graph construction"),
        };
        if !definition.local_contexts().is_empty() && !recursive {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::LocalContextGraph {
                definition: definition.identity(),
            });
        }
        if recursive
            && let Some(unsupported) = published.iter().find(|identity| {
                identity.role() != definition.identity().role()
                    || artifact_definition(artifact, **identity)
                        .is_none_or(|definition| definition.entry_ordinal().is_none())
            })
        {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::UnsupportedRole {
                definition: *unsupported,
            });
        }

        let indexes: HashMap<_, _> = closure
            .iter()
            .copied()
            .enumerate()
            .map(|(index, identity)| (identity, index))
            .collect();
        let mut specs = Vec::with_capacity(closure.len());
        for identity in &closure {
            let definition = artifact_definition(artifact, *identity)
                .expect("the validated closure contains only manifest definitions");
            let materials = match materialize_definition(artifact, *identity, owner) {
                Ok(materials) => materials,
                Err(reason) => return StaticEntryAdmission::NonNative(reason),
            };
            let local_contexts = definition
                .local_contexts()
                .iter()
                .map(|target| {
                    LocalContextBinding::Group(
                        *indexes
                            .get(target)
                            .expect("the complete closure contains every local context"),
                    )
                })
                .collect();
            specs.push(CodeBindingSpec {
                epoch_owner: Some(Arc::clone(&epoch)),
                slot_owners: Vec::new(),
                materials,
                local_contexts,
            });
        }
        let bindings = CodeBinding::batch(specs);

        let mut scc_group = Vec::with_capacity(published.len());
        for identity in &published {
            let Some(function) = module
                .functions
                .iter()
                .find(|function| function.entry.0 == identity.entry_label())
            else {
                return StaticEntryAdmission::NonNative(
                    StaticEntryFallback::MissingDefinitionFunction {
                        definition: *identity,
                    },
                );
            };
            let Some(name) = module.atom(function.name).cloned() else {
                return StaticEntryAdmission::NonNative(
                    StaticEntryFallback::MissingDefinitionFunction {
                        definition: *identity,
                    },
                );
            };
            scc_group.push((name, function.arity));
        }
        let native_recursion_sites = (definition.identity().role()
            == NativeFunctionRole::FusedEntry)
            .then(|| {
                let retained_entries: Vec<_> = published
                    .iter()
                    .map(|identity| identity.entry_label())
                    .collect();
                crate::compiler::static_fused_native_resume_sites(
                    module,
                    definition.identity().entry_label(),
                    &retained_entries,
                    bif_table,
                )
            })
            .flatten();

        let mut entries = Vec::with_capacity(published.len());
        for (identity, (function, arity)) in published.into_iter().zip(scc_group.iter()) {
            let function_ir = module
                .functions
                .iter()
                .find(|candidate| {
                    module.atom(candidate.name) == Some(function) && candidate.arity == *arity
                })
                .expect("published SCC members were resolved from this module");
            let Some(descriptor) = artifact
                .registration
                .entries()
                .iter()
                .find(|descriptor| descriptor.definition() == identity)
            else {
                return StaticEntryAdmission::NonNative(
                    StaticEntryFallback::MissingEntryDescriptor {
                        definition: identity,
                    },
                );
            };
            let binding = Arc::clone(
                bindings
                    .get(indexes[&identity])
                    .expect("every published definition has a binding"),
            );
            let target = Arc::new(PublishedNativeTarget::new(
                NativeTarget {
                    entry: descriptor.entry(),
                    code_ctx: binding.code_ctx().cast::<CodeCtx>(),
                },
                binding,
            ));
            entries.push(StaticBoundEntry {
                function: function.clone(),
                arity: *arity,
                target,
                recursive,
                scc_group: if recursive {
                    scc_group.clone()
                } else {
                    Vec::new()
                },
                native_recursion_sites: native_recursion_sites.clone(),
                ext_callable: !recursive
                    && crate::compiler::static_entry_ext_callable(module, function_ir),
                #[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
                boundary_metadata: crate::compiler::NativeBoundaryMetadata::new(
                    module,
                    identity,
                    native_recursion_sites.is_some().then_some(identity),
                ),
            });
        }
        StaticEntryAdmission::Bound(StaticBoundGraph { entries })
    }
}

#[cfg(feature = "unsafe-jit")]
fn artifact_definition(
    artifact: &ReconciledArtifact,
    identity: NativeFunctionIdentity,
) -> Option<&dreamvm_native_code::ArtifactDefinition> {
    artifact
        .manifest
        .definitions()
        .iter()
        .find(|definition| definition.identity() == identity)
}

#[cfg(feature = "unsafe-jit")]
fn definition_closure(
    artifact: &ReconciledArtifact,
    roots: impl IntoIterator<Item = NativeFunctionIdentity>,
) -> Result<Vec<NativeFunctionIdentity>, StaticEntryFallback> {
    let mut closure = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(identity) = pending.pop() {
        if !closure.insert(identity) {
            continue;
        }
        let Some(definition) = artifact_definition(artifact, identity) else {
            return Err(StaticEntryFallback::MissingDefinition {
                definition: identity,
            });
        };
        for &target in definition.local_contexts() {
            if artifact_definition(artifact, target).is_none() {
                return Err(StaticEntryFallback::InvalidLocalContext {
                    definition: identity,
                    target,
                });
            }
            pending.push(target);
        }
    }
    Ok(closure.into_iter().collect())
}

#[cfg(feature = "unsafe-jit")]
fn recursive_members(
    artifact: &ReconciledArtifact,
    root: NativeFunctionIdentity,
    closure: &[NativeFunctionIdentity],
) -> Vec<NativeFunctionIdentity> {
    closure
        .iter()
        .copied()
        .filter(|identity| {
            if *identity == root {
                return true;
            }
            let mut seen = BTreeSet::new();
            let mut pending = vec![*identity];
            while let Some(candidate) = pending.pop() {
                if !seen.insert(candidate) {
                    continue;
                }
                let definition = artifact_definition(artifact, candidate)
                    .expect("the complete closure contains only manifest definitions");
                if definition.local_contexts().contains(&root) {
                    return true;
                }
                pending.extend(definition.local_contexts().iter().copied());
            }
            false
        })
        .collect()
}

/// Typed reason an exact retained artifact stays on bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticEntryFallback {
    /// The requested MFA is absent from the committed module.
    MissingFunction,
    /// The manifest deliberately carries no native catalog entry.
    NoCatalogEntry,
    /// More than one catalog definition claims one BEAM entry label.
    AmbiguousCatalogEntry,
    /// The generation-local runtime deopt backstop retired this publication.
    RuntimeDeopt,
    /// This bounded slice does not yet bind recursive or fused entry roles.
    UnsupportedRole {
        /// Definition kept on bytecode.
        definition: NativeFunctionIdentity,
    },
    /// This bounded slice does not yet construct a multi-definition context.
    LocalContextGraph {
        /// Definition kept on bytecode.
        definition: NativeFunctionIdentity,
    },
    /// A manifest context edge does not resolve inside the retained artifact.
    InvalidLocalContext {
        /// Definition carrying the invalid edge.
        definition: NativeFunctionIdentity,
        /// Missing context target.
        target: NativeFunctionIdentity,
    },
    /// A required definition is absent from the retained manifest.
    MissingDefinition {
        /// Missing definition identity.
        definition: NativeFunctionIdentity,
    },
    /// A published recursive member is absent from the exact lowered module.
    MissingDefinitionFunction {
        /// Definition with no matching BEAM function.
        definition: NativeFunctionIdentity,
    },
    /// A catalog definition has no retained function descriptor.
    MissingEntryDescriptor {
        /// Definition missing its linked descriptor.
        definition: NativeFunctionIdentity,
    },
    /// One canonical material cannot be decoded or projected.
    Material {
        /// Definition owning the material.
        definition: NativeFunctionIdentity,
        /// Dense material ordinal.
        ordinal: u32,
        /// Stable failure class.
        reason: StaticMaterialFallback,
    },
}

/// Stable class of runtime materialization failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticMaterialFallback {
    /// The canonical envelope or payload is invalid.
    Decode,
    /// An operand vector refers forward or outside its definition.
    LiteralReference,
    /// A retained coordinate lies outside the exact activated module image.
    ForeignCoordinate,
    /// The active native ABI cannot project the selected resident value.
    ResidentAuthorityUnavailable,
    /// Prepublication material storage reservation failed.
    Storage,
}

#[cfg(feature = "unsafe-jit")]
pub(crate) enum StaticEntryAdmission {
    Absent,
    CandidateFallback(CandidateFallback),
    NonNative(StaticEntryFallback),
    Bound(StaticBoundGraph),
}

#[cfg(feature = "unsafe-jit")]
pub(crate) struct StaticBoundGraph {
    entries: Vec<StaticBoundEntry>,
}

#[cfg(feature = "unsafe-jit")]
impl StaticBoundGraph {
    pub(crate) fn into_entries(self) -> Vec<StaticBoundEntry> {
        self.entries
    }
}

#[cfg(feature = "unsafe-jit")]
pub(crate) struct StaticBoundEntry {
    function: Atom,
    arity: u32,
    target: Arc<PublishedNativeTarget>,
    recursive: bool,
    scc_group: Vec<(Atom, u32)>,
    native_recursion_sites: Option<Arc<[dreamvm_interp::NativeRecursionSite]>>,
    ext_callable: bool,
    #[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
    boundary_metadata: crate::compiler::NativeBoundaryMetadata,
}

#[cfg(feature = "unsafe-jit")]
impl StaticBoundEntry {
    pub(crate) fn function(&self) -> &Atom {
        &self.function
    }

    pub(crate) const fn arity(&self) -> u32 {
        self.arity
    }

    pub(crate) fn code_ptr(&self) -> *const u8 {
        self.target.target.entry as *const () as *const u8
    }

    pub(crate) fn code_ctx(&self) -> *const crate::context::JitCodeCtx {
        self.target.target.code_ctx.cast()
    }

    pub(crate) const fn ext_callable(&self) -> bool {
        self.ext_callable
    }

    pub(crate) const fn recursive(&self) -> bool {
        self.recursive
    }

    pub(crate) fn scc_group(&self) -> &[(Atom, u32)] {
        &self.scc_group
    }

    pub(crate) fn native_recursion_sites(
        &self,
    ) -> Option<Arc<[dreamvm_interp::NativeRecursionSite]>> {
        self.native_recursion_sites.clone()
    }

    pub(crate) fn has_native_resume(&self) -> bool {
        self.native_recursion_sites.is_some()
    }

    pub(crate) fn target(&self) -> Arc<PublishedNativeTarget> {
        Arc::clone(&self.target)
    }

    #[cfg(all(feature = "unsafe-jit", feature = "test-observability"))]
    pub(crate) fn boundary_metadata(&self) -> &crate::compiler::NativeBoundaryMetadata {
        &self.boundary_metadata
    }

    #[cfg(test)]
    pub(crate) fn local_contexts_for_test(&self) -> &[usize] {
        self.target.local_contexts_for_test()
    }
}

#[cfg(feature = "unsafe-jit")]
fn materialize_definition(
    artifact: &ReconciledArtifact,
    identity: NativeFunctionIdentity,
    owner: &ActivatedExecutionModule,
) -> Result<MaterializationStore, StaticEntryFallback> {
    let definition = artifact
        .manifest
        .definitions()
        .iter()
        .find(|definition| definition.identity() == identity)
        .expect("catalog definition exists in its manifest");
    let descriptors: Vec<_> = artifact
        .registration
        .materials()
        .iter()
        .copied()
        .filter(|descriptor| descriptor.definition() == identity)
        .collect();
    let mut store = MaterializationStore::default();
    let mut refs: Vec<Option<MaterialRef>> = Vec::with_capacity(descriptors.len());
    for (ordinal, (expected, descriptor)) in definition
        .materials()
        .iter()
        .copied()
        .zip(descriptors)
        .enumerate()
    {
        let decoded =
            decode_static_artifact_material(expected, descriptor.bytes()).map_err(|source| {
                StaticEntryFallback::Material {
                    definition: identity,
                    ordinal: ordinal as u32,
                    reason: classify_material_error(&source),
                }
            })?;
        let (material, is_literal) = match decoded {
            DecodedArtifactMaterial::Literal(value) => (store.pin_literal(value), true),
            DecodedArtifactMaterial::SelectCases(cases) => (store.pin_cases(cases), false),
            DecodedArtifactMaterial::OperandEncoding(operands) => {
                let mut projected = Vec::with_capacity(operands.len());
                for operand in operands {
                    projected.push(match operand {
                        DecodedArtifactOperand::Immediate(value) => {
                            MaterialOperand::immediate(value)
                        }
                        DecodedArtifactOperand::Literal(reference) => {
                            let Some(material) = refs.get(reference as usize).copied().flatten()
                            else {
                                return Err(StaticEntryFallback::Material {
                                    definition: identity,
                                    ordinal: ordinal as u32,
                                    reason: StaticMaterialFallback::LiteralReference,
                                });
                            };
                            MaterialOperand::literal(material)
                        }
                    });
                }
                (store.pin_encodings(projected), false)
            }
            DecodedArtifactMaterial::BitSyntaxCommands(commands) => {
                (store.pin_bs_commands(commands).0, false)
            }
            DecodedArtifactMaterial::ModuleValueCoordinate(coordinate) => {
                let value =
                    decoded_module_literal(owner.module(), coordinate).map_err(|reason| {
                        StaticEntryFallback::Material {
                            definition: identity,
                            ordinal: ordinal as u32,
                            reason,
                        }
                    })?;
                let material = store.pin_module_value(value);
                store.bind_module_values(owner).map_err(|source| {
                    StaticEntryFallback::Material {
                        definition: identity,
                        ordinal: ordinal as u32,
                        reason: classify_material_binding_error(source),
                    }
                })?;
                (material, true)
            }
            DecodedArtifactMaterial::ModuleSelectCases(cases) => {
                let mut values = Vec::with_capacity(cases.len());
                for (value, label) in cases {
                    values.push((
                        decoded_module_value(owner.module(), value).ok_or(
                            StaticEntryFallback::Material {
                                definition: identity,
                                ordinal: ordinal as u32,
                                reason: StaticMaterialFallback::ForeignCoordinate,
                            },
                        )?,
                        label,
                    ));
                }
                let material = store.pin_module_cases(values);
                store.bind_module_values(owner).map_err(|source| {
                    StaticEntryFallback::Material {
                        definition: identity,
                        ordinal: ordinal as u32,
                        reason: classify_material_binding_error(source),
                    }
                })?;
                (material, false)
            }
        };
        refs.push(is_literal.then_some(material));
    }
    Ok(store)
}

#[cfg(feature = "unsafe-jit")]
fn decoded_module_literal(
    module: &DreamModule,
    coordinate: u32,
) -> Result<ModuleValue, StaticMaterialFallback> {
    module
        .literal_image
        .indices()
        .nth(coordinate as usize)
        .map(ModuleValue::Image)
        .ok_or(StaticMaterialFallback::ForeignCoordinate)
}

#[cfg(feature = "unsafe-jit")]
fn decoded_module_value(
    module: &DreamModule,
    value: DecodedArtifactModuleValue,
) -> Option<ModuleValue> {
    Some(match value {
        DecodedArtifactModuleValue::Small(value) => ModuleValue::Small(value),
        DecodedArtifactModuleValue::Atom(ordinal) => {
            ModuleValue::Atom(module.atom_image.indices().nth(ordinal as usize)?)
        }
        DecodedArtifactModuleValue::Nil => ModuleValue::Nil,
        DecodedArtifactModuleValue::Image(ordinal) => {
            ModuleValue::Image(module.literal_image.indices().nth(ordinal as usize)?)
        }
    })
}

#[cfg(feature = "unsafe-jit")]
fn classify_material_binding_error(source: MaterialBindingError) -> StaticMaterialFallback {
    match source {
        MaterialBindingError::ForeignCoordinate => StaticMaterialFallback::ForeignCoordinate,
        MaterialBindingError::ResidentAuthorityUnavailable => {
            StaticMaterialFallback::ResidentAuthorityUnavailable
        }
        MaterialBindingError::Storage => StaticMaterialFallback::Storage,
    }
}

#[cfg(feature = "unsafe-jit")]
fn classify_material_error(_source: &StaticArtifactMaterialDecodeError) -> StaticMaterialFallback {
    StaticMaterialFallback::Decode
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use cranelift_object::object::{self, Object as _, ObjectSection as _, ObjectSymbol as _};
    use dreamvm_atom_table::AtomTable;
    #[cfg(feature = "unsafe-jit")]
    use dreamvm_code_server::CodeServer;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{
        ArtifactEntryOrdinal, ArtifactManifest, CodeCtx, NativeFrame, PersistentArtifactKey,
        RuntimeIdentity, StaticArtifactRegistrationPlan, StaticEntryDescriptor,
        StaticMaterialDescriptor,
    };
    use dreamvm_term::BifRef;
    #[cfg(feature = "unsafe-jit")]
    use dreamvm_term::VmIdentityDomain;
    use sha2::{Digest, Sha256};

    use super::*;

    extern "C" fn retained_entry(_frame: *mut NativeFrame, _ctx: *const CodeCtx) -> u64 {
        0
    }

    #[cfg(feature = "unsafe-jit")]
    fn activate(module: DreamModule) -> Arc<ActivatedExecutionModule> {
        let atoms = Arc::new(AtomTable::default());
        let mut code_server = CodeServer::new(VmIdentityDomain::new(), atoms);
        code_server
            .activate_default_direct(Arc::new(module))
            .expect("static artifact test module activates")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn provider_test_bif(args: &[dreamvm_term::Term]) -> dreamvm_error::NativeOutcome {
        dreamvm_error::NativeOutcome::Return(
            args.first()
                .cloned()
                .unwrap_or_else(|| dreamvm_term::Term::from(0_i64)),
        )
    }

    fn independent_bif_abi_fingerprint(table: &BifTable) -> Fingerprint {
        let mut hasher = Sha256::new();
        hasher.update(b"DREAM_STATIC_BIF_ABI_V2");
        hasher.update((table.total_len() as u64).to_le_bytes());
        for index in 0..table.total_len() {
            let bif = BifRef::new(index as u32);
            let entry = table
                .entry_view(bif)
                .unwrap_or_else(|| panic!("legacy table row {index} is dense"));
            hasher.update((index as u64).to_le_bytes());
            legacy_hash_string(&mut hasher, entry.module);
            legacy_hash_string(&mut hasher, entry.function);
            hasher.update(entry.arity.to_le_bytes());
            legacy_hash_optional_string(&mut hasher, entry.capability);
            hasher.update([match entry.visibility {
                dreamvm_error::BifVisibility::Public => 0,
                dreamvm_error::BifVisibility::PrivateNif => 1,
            }]);
            legacy_hash_string(&mut hasher, entry.native_impl);
            legacy_hash_string(&mut hasher, entry.origin);
            hasher.update([u8::from(
                table.lookup(entry.module, entry.function, entry.arity) == Some(bif),
            )]);
            hasher.update([u8::from(
                table.lookup_nif_intercept(entry.module, entry.function, entry.arity) == Some(bif),
            )]);
            hasher.update([u8::from(table.bif_may_trap(bif))]);
            hasher.update([u8::from(table.requires_wrapper(bif))]);
        }
        Fingerprint::new(hasher.finalize().into())
    }

    fn legacy_hash_string(hasher: &mut Sha256, value: &str) {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }

    fn legacy_hash_optional_string(hasher: &mut Sha256, value: Option<&str>) {
        match value {
            Some(value) => {
                hasher.update([1]);
                legacy_hash_string(hasher, value);
            }
            None => hasher.update([0]),
        }
    }

    pub(crate) fn runtime_identity(bif_abi: Fingerprint) -> RuntimeIdentity {
        RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi,
        }
    }

    fn provider(bif_abi: Fingerprint) -> StaticArtifactProvider {
        crate::compiler::current_static_artifact_provider(runtime_identity(bif_abi))
    }

    pub(crate) fn fixture_artifact(
        bif_abi: Fingerprint,
        fixture: &str,
        function_name: &str,
        arity: u32,
    ) -> (
        DreamModule,
        &'static StaticArtifactRegistration,
        AtomIndex,
        u32,
    ) {
        fixture_artifact_with_entry(bif_abi, fixture, function_name, arity, retained_entry)
    }

    pub(crate) fn fixture_artifact_with_entry(
        bif_abi: Fingerprint,
        fixture: &str,
        function_name: &str,
        arity: u32,
        entry: unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64,
    ) -> (
        DreamModule,
        &'static StaticArtifactRegistration,
        AtomIndex,
        u32,
    ) {
        fixture_artifact_with_entries(bif_abi, fixture, function_name, arity, |_| Some(entry))
    }

    pub(crate) fn fixture_artifact_with_entries(
        bif_abi: Fingerprint,
        fixture: &str,
        function_name: &str,
        arity: u32,
        entry_for: impl Fn(
            NativeFunctionIdentity,
        )
            -> Option<unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64>,
    ) -> (
        DreamModule,
        &'static StaticArtifactRegistration,
        AtomIndex,
        u32,
    ) {
        let (module, registration) =
            fixture_artifact_registration_with_entries(bif_abi, fixture, entry_for);
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == function_name)
                    && function.arity == arity
            })
            .unwrap_or_else(|| panic!("{fixture} contains {function_name}/{arity}"));
        let function_atom = module
            .atom(function.name)
            .expect("selected function belongs to the fixture atom image");
        let activated_function = AtomTable::default()
            .intern(function_atom.as_str())
            .expect("fixture function activates in the test atom table");
        let function_arity = function.arity;
        assert!(
            registration
                .entries()
                .iter()
                .any(|entry| { entry.definition().entry_label() == function.entry.0 }),
            "{fixture} has a catalog definition for {function_name}"
        );
        (module, registration, activated_function, function_arity)
    }

    pub(crate) fn fixture_artifact_registration(
        bif_abi: Fingerprint,
        fixture: &str,
    ) -> (DreamModule, &'static StaticArtifactRegistration) {
        fixture_artifact_registration_with_entries(bif_abi, fixture, |_| Some(retained_entry))
    }

    fn fixture_artifact_registration_with_entries(
        bif_abi: Fingerprint,
        fixture: &str,
        entry_for: impl Fn(
            NativeFunctionIdentity,
        )
            -> Option<unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64>,
    ) -> (DreamModule, &'static StaticArtifactRegistration) {
        let bif_table = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .unwrap_or_else(|error| panic!("{fixture} fixture parses: {error}"));
        let module = lower(&repr, &bif_table)
            .unwrap_or_else(|error| panic!("{fixture} fixture lowers: {error}"));
        let live_bif = static_bif_abi_fingerprint(&bif_table).expect("dense fixture BIF table");
        let key: PersistentArtifactKey = crate::compiler::static_artifact_key(
            module.metadata.source_identity,
            runtime_identity(live_bif),
        )
        .expect("raw fixture has a persistent key");
        let product = crate::compiler::emit_static_module_artifact(&module, &key, &bif_table)
            .unwrap_or_else(|error| panic!("{fixture} artifact emission succeeds: {error}"))
            .unwrap_or_else(|| panic!("{fixture} has native definitions"));
        let manifest = if bif_abi == live_bif {
            product.manifest().clone()
        } else {
            let stale_key = crate::compiler::static_artifact_key(
                module.metadata.source_identity,
                runtime_identity(bif_abi),
            )
            .expect("raw fixture has a persistent stale test key");
            ArtifactManifest::try_new(
                stale_key,
                product.manifest().object(),
                product.manifest().abi(),
                product.manifest().definitions().to_vec(),
                product.manifest().rejected_entries().to_vec(),
                product.manifest().relocations().to_vec(),
            )
            .expect("stale runtime inventory remains a structurally valid manifest")
        };
        let plan = StaticArtifactRegistrationPlan::from_manifest(&manifest);
        let entries: &'static [StaticEntryDescriptor] = Box::leak(
            plan.entries()
                .iter()
                .map(|planned| {
                    let definition = planned.symbol().function();
                    StaticEntryDescriptor::new(
                        entry_for(definition).unwrap_or(retained_entry),
                        definition,
                        ArtifactEntryOrdinal::new(planned.ordinal().get()),
                    )
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let file = object::File::parse(product.object()).expect("finished fixture object parses");
        let materials: &'static [StaticMaterialDescriptor] = Box::leak(
            plan.materials()
                .iter()
                .map(|material| {
                    let symbol_name = material.linker_name(product.manifest().artifact());
                    let symbol = file
                        .symbol_by_name(&symbol_name)
                        .unwrap_or_else(|| panic!("fixture object contains {symbol_name}"));
                    let section = file
                        .section_by_index(symbol.section_index().expect("material section"))
                        .expect("material section resolves");
                    let offset = usize::try_from(symbol.address() - section.address())
                        .expect("material offset fits usize");
                    let size = usize::try_from(symbol.size()).expect("material size fits usize");
                    let bytes =
                        &section.data().expect("material section bytes")[offset..offset + size];
                    let bytes = Box::leak(bytes.to_vec().into_boxed_slice());
                    StaticMaterialDescriptor::new(material.definition(), material.ordinal(), bytes)
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let manifest: &'static [u8] = Box::leak(manifest.canonical_bytes().into_boxed_slice());
        let registration = Box::leak(Box::new(StaticArtifactRegistration::new(
            plan.artifact(),
            manifest,
            materials,
            entries,
        )));
        (module, registration)
    }

    fn artifact(
        bif_abi: Fingerprint,
    ) -> (
        DreamModule,
        &'static StaticArtifactRegistration,
        AtomIndex,
        u32,
    ) {
        fixture_artifact(bif_abi, "arith", "add", 2)
    }

    #[test]
    fn catalog_installation_validates_structure_without_an_ambient_bif_table() {
        let live = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (_, exact, _, _) = artifact(live);
        let exact_catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([exact])), &provider(live))
                .expect("exact catalog validates");
        assert_eq!(exact_catalog.artifacts.len(), 1);

        let stale = Fingerprint::new([0x7f; 32]);
        let (_, stale_registration, _, _) = artifact(stale);
        let stale_catalog = StaticArtifactCatalog::reconcile(
            Box::leak(Box::new([stale_registration])),
            &provider(stale),
        )
        .expect("BIF reconciliation is deferred to the process table");
        assert_eq!(stale_catalog.artifacts.len(), 1);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn installed_provider_uses_live_helper_and_bif_inventories() {
        let mut table = BifTable::new();
        let bare_bif = static_bif_abi_fingerprint(&table).expect("dense bare BIF table");
        table.extend_entries([dreamvm_error::BifRegistration::manual(
            "dreamvm_provider_test",
            "identity",
            1,
            1,
            provider_test_bif,
            dreamvm_error::BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        )]);
        let live_bif = static_bif_abi_fingerprint(&table).expect("dense assembled BIF table");
        assert_ne!(live_bif, bare_bif);
        let live_helper = dreamvm_native_code::helper_abi_fingerprint();
        let mut claimed = runtime_identity(Fingerprint::new([0x72; 32]));
        claimed.helper_abi = Fingerprint::new([0x73; 32]);
        assert_ne!(claimed.bif_abi, live_bif);
        assert_ne!(claimed.helper_abi, live_helper);

        let provider = current_linked_static_artifact_provider(claimed, &table)
            .expect("the executable inventories are complete");
        assert_eq!(provider.dimensions().runtime.bif_abi, live_bif);
        assert_eq!(provider.dimensions().runtime.helper_abi, live_helper);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn delegated_bif_fingerprint_preserves_canonical_bytes_and_diagnostic() {
        let mut table = BifTable::with_capabilities(&["clock"]);
        table.extend_entries([dreamvm_error::BifRegistration::manual(
            "dreamvm_provider_test",
            "identity",
            1,
            1,
            provider_test_bif,
            dreamvm_error::BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        )]);

        let delegated = static_bif_abi_fingerprint(&table).expect("dense assembled table");
        assert_eq!(delegated, independent_bif_abi_fingerprint(&table));
        assert_eq!(
            delegated.as_bytes(),
            table
                .abi_fingerprint()
                .expect("canonical producer sees the same dense table")
                .as_bytes()
        );
        assert_eq!(
            StaticBifInventoryError::MissingDenseEntry { index: 7 }.to_string(),
            "static BIF table has no entry at dense index 7"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn static_portable_coordinates_reject_out_of_range_ordinals_before_binding() {
        let bif_table = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("bignum_literal"))
            .expect("bignum fixture parses");
        let module = lower(&repr, &bif_table).expect("bignum fixture lowers");
        let owner = activate(module);

        assert_eq!(
            decoded_module_literal(owner.module(), u32::MAX),
            Err(StaticMaterialFallback::ForeignCoordinate)
        );
        assert_eq!(
            decoded_module_value(owner.module(), DecodedArtifactModuleValue::Atom(u32::MAX)),
            None
        );
        assert_eq!(
            decoded_module_value(owner.module(), DecodedArtifactModuleValue::Image(u32::MAX)),
            None
        );
    }

    #[test]
    fn catalog_visibility_compares_each_assembly_runtime_axis() {
        use dreamvm_native_code::ArtifactDimensionKind;

        let live_bif = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (module, registration, _, _) = artifact(live_bif);
        let beam = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => beam,
            BeamSourceIdentity::Synthetic => panic!("fixture source must be persistent"),
        };
        let assert_mismatch = |runtime: RuntimeIdentity, expected| {
            let provider = crate::compiler::current_static_artifact_provider(runtime);
            let catalog =
                StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &provider)
                    .expect("runtime mismatch is typed candidate fallback");
            assert!(catalog.artifacts.is_empty());
            assert_eq!(
                catalog.candidate_fallbacks.get(&beam),
                Some(&CandidateFallback::DimensionMismatch { kind: expected })
            );
        };

        let mut runtime = runtime_identity(live_bif);
        runtime.otp_release.push_str("-stale");
        assert_mismatch(runtime, ArtifactDimensionKind::RuntimeOtpRelease);

        let mut runtime = runtime_identity(live_bif);
        runtime.runtime_profile.push_str("-stale");
        assert_mismatch(runtime, ArtifactDimensionKind::RuntimeProfile);

        let mut runtime = runtime_identity(live_bif);
        runtime
            .runtime_archives
            .insert("stale".to_owned(), Fingerprint::new([0x91; 32]));
        assert_mismatch(runtime, ArtifactDimensionKind::RuntimeArchives);

        let mut runtime = runtime_identity(live_bif);
        runtime.features.insert("stale".to_owned());
        assert_mismatch(runtime, ArtifactDimensionKind::RuntimeFeatures);

        let mut runtime = runtime_identity(live_bif);
        runtime.capabilities.insert("stale".to_owned());
        assert_mismatch(runtime, ArtifactDimensionKind::RuntimeCapabilities);
    }

    #[test]
    fn catalog_visibility_requires_compatible_concrete_provider_prefixes() {
        use dreamvm_native_code::{
            AbiCompatibilityError, AbiHeader, AbiKind, AbiLayout, ArtifactManifest,
            ArtifactManifestDecodeLimits, ArtifactProviderCompatibilityError,
        };

        let live = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (module, registration, _, _) = artifact(live);
        let manifest = ArtifactManifest::decode(
            registration.manifest_bytes(),
            ArtifactManifestDecodeLimits::default(),
        )
        .expect("emitted manifest decodes");
        let required = manifest.abi();
        let current = provider(live);
        let make_provider = |runtime_ctx, code_ctx, native_frame| {
            StaticArtifactProvider::new(
                current.dimensions().clone(),
                runtime_ctx,
                code_ctx,
                native_frame,
                required.helper_catalog(),
                required.helper_count(),
            )
        };
        let header = |requirement: dreamvm_native_code::AbiRequirement| {
            AbiHeader::new(
                requirement.kind,
                requirement.minimum_version,
                requirement.minimum_layout,
            )
        };
        let beam = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => beam,
            BeamSourceIdentity::Synthetic => panic!("fixture source must be persistent"),
        };

        let runtime = required.runtime_ctx();
        let undersized = make_provider(
            AbiHeader::new(
                runtime.kind,
                runtime.minimum_version,
                AbiLayout::new(
                    runtime.minimum_layout.size() - 1,
                    runtime.minimum_layout.align(),
                ),
            ),
            header(required.code_ctx()),
            header(required.native_frame()),
        );
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &undersized)
                .expect("undersized provider is typed candidate fallback");
        assert!(catalog.artifacts.is_empty());
        assert!(matches!(
            catalog.candidate_fallbacks.get(&beam),
            Some(CandidateFallback::ProviderIncompatible {
                reason: ArtifactProviderCompatibilityError::RuntimeCtx(
                    AbiCompatibilityError::Layout { .. }
                ),
            })
        ));

        let code = required.code_ctx();
        let mismatched = make_provider(
            header(runtime),
            AbiHeader::new(
                AbiKind::RUNTIME_CTX,
                code.minimum_version,
                code.minimum_layout,
            ),
            header(required.native_frame()),
        );
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &mismatched)
                .expect("mismatched provider is typed candidate fallback");
        assert!(catalog.artifacts.is_empty());
        assert!(matches!(
            catalog.candidate_fallbacks.get(&beam),
            Some(CandidateFallback::ProviderIncompatible {
                reason: ArtifactProviderCompatibilityError::CodeCtx(
                    AbiCompatibilityError::Kind { .. }
                ),
            })
        ));

        let extended_header = |requirement: dreamvm_native_code::AbiRequirement| {
            AbiHeader::new(
                requirement.kind,
                requirement.minimum_version,
                AbiLayout::new(
                    requirement.minimum_layout.size() + 64,
                    requirement.minimum_layout.align(),
                ),
            )
        };
        let extended = make_provider(
            extended_header(runtime),
            extended_header(code),
            extended_header(required.native_frame()),
        );
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &extended)
                .expect("oversized compatible prefixes remain admissible");
        assert_eq!(catalog.artifacts.len(), 1);
        assert!(catalog.candidate_fallbacks.is_empty());
    }

    #[test]
    fn duplicate_exact_current_is_fatal_but_inactive_sources_remain_addressable() {
        const MANIFEST_KEY_VERSION_OFFSET: usize = 8 + 4 + 4 + 8 + 8;

        let live = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (module, exact, _, _) = artifact(live);
        assert!(matches!(
            StaticArtifactCatalog::reconcile(
                Box::leak(Box::new([exact, exact])),
                &provider(live),
            ),
            Err(StaticCatalogInstallError::DuplicateArtifact { artifact })
                if artifact == exact.artifact()
        ));

        let mut key_v1_manifest = exact.manifest_bytes().to_vec();
        key_v1_manifest[MANIFEST_KEY_VERSION_OFFSET..MANIFEST_KEY_VERSION_OFFSET + 2]
            .copy_from_slice(&1_u16.to_le_bytes());
        *key_v1_manifest.last_mut().expect("manifest has a tail") ^= 0xff;
        let inactive = Box::leak(Box::new(StaticArtifactRegistration::new(
            ArtifactKeyDigest::new([0x91; 32]),
            Box::leak(key_v1_manifest.into_boxed_slice()),
            &[],
            &[],
        )));
        let catalog = StaticArtifactCatalog::reconcile(
            Box::leak(Box::new([&*inactive, &*inactive])),
            &provider(live),
        )
        .expect("duplicate inactive candidates are ordinary unavailability");
        let beam = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => beam,
            BeamSourceIdentity::Synthetic => panic!("real fixture must retain raw source"),
        };
        assert!(catalog.artifacts.is_empty());
        assert!(matches!(
            catalog.candidate_fallbacks.get(&beam),
            Some(CandidateFallback::InactiveKeyEncoding {
                encoding_version: 1
            })
        ));
    }

    #[test]
    fn malformed_exact_current_catalog_is_fatal_before_visibility() {
        let live = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (_, exact, _, _) = artifact(live);
        let bytes = exact.manifest_bytes();
        let key_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
        let malformed = Box::leak(Box::new(StaticArtifactRegistration::new(
            exact.artifact(),
            Box::leak(bytes[..24 + key_len].to_vec().into_boxed_slice()),
            &[],
            &[],
        )));
        assert!(matches!(
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([&*malformed])), &provider(live),),
            Err(StaticCatalogInstallError::Validation {
                source: StaticArtifactValidationError::Manifest(
                    dreamvm_native_code::ArtifactManifestError::Truncated
                ),
                ..
            })
        ));
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn exact_entry_binds_and_dispatch_reset_retires_publication() {
        let bif = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (module, registration, function, arity) = artifact(bif);
        let owner = activate(module);
        let module = owner.module();
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &provider(bif))
                .expect("catalog validates");
        let bif_table = BifTable::new();
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::default());
        let StaticEntryAdmission::Bound(graph) = catalog.bind_entry(
            &owner,
            Some(module),
            &function,
            arity,
            &bif_table,
            Arc::clone(&epoch),
        ) else {
            panic!("exact ordinary entry must bind")
        };
        let mut entries = graph.into_entries();
        assert_eq!(entries.len(), 1);
        let entry = entries.pop().unwrap();

        let key = (module.module_name().clone(), function.atom().clone(), arity);
        let mut dispatch = crate::dispatch::DispatchTable::default();
        dispatch.install_target(&key, entry.target(), epoch.load());
        let slot = Arc::clone(dispatch.get(&key).expect("publication creates a slot"));
        assert!(!slot.is_trampoline());

        epoch.bump();
        dispatch.reset_all(epoch.load());
        assert!(slot.is_trampoline());
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn bif_mismatch_and_unrepresented_generation_stay_non_native() {
        let stale_bif = Fingerprint::new([0x55; 32]);
        let (module, registration, function, arity) = artifact(stale_bif);
        let owner = activate(module);
        let module = owner.module();
        let catalog = StaticArtifactCatalog::reconcile(
            Box::leak(Box::new([registration])),
            &provider(stale_bif),
        )
        .expect("catalog validates");
        let bif_table = BifTable::new();
        assert!(matches!(
            catalog.bind_entry(
                &owner,
                Some(module),
                &function,
                arity,
                &bif_table,
                Arc::new(dreamvm_interp::CodeLoadEpoch::default()),
            ),
            StaticEntryAdmission::CandidateFallback(CandidateFallback::RuntimeFingerprint {
                kind: RuntimeFingerprintKind::BifAbi,
                ..
            })
        ));

        let bif_table = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("compare"))
            .expect("different fixture parses");
        let other = lower(&repr, &bif_table).expect("different fixture lowers");
        let other = activate(other);
        let other_module = other.module();
        let other_function_atom = other
            .atom(other_module.functions[0].name)
            .expect("fixture function belongs to its atom image");
        let other_function = AtomTable::default()
            .intern(other_function_atom.atom().as_str())
            .expect("fixture function activates in the test atom table");
        assert!(matches!(
            catalog.bind_entry(
                &other,
                Some(other_module),
                &other_function,
                other_module.functions[0].arity,
                &bif_table,
                Arc::new(dreamvm_interp::CodeLoadEpoch::default()),
            ),
            StaticEntryAdmission::Absent
        ));
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn recursive_fixture_binds_the_complete_scc_context_group() {
        let bif_table = BifTable::new();
        let bif = static_bif_abi_fingerprint(&bif_table).expect("dense BIF table");
        let (module, registration, function, arity) = fixture_artifact(bif, "rec_mutual", "ta", 1);
        let owner = activate(module);
        let module = owner.module();
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &provider(bif))
                .expect("recursive catalog validates");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::default());

        let graph = match catalog.bind_entry(
            &owner,
            Some(module),
            &function,
            arity,
            &bif_table,
            Arc::clone(&epoch),
        ) {
            StaticEntryAdmission::Bound(graph) => graph,
            StaticEntryAdmission::NonNative(reason) => {
                panic!("exact recursive entry must bind, got {reason:?}")
            }
            StaticEntryAdmission::CandidateFallback(reason) => {
                panic!("exact recursive entry must not fall back, got {reason:?}")
            }
            StaticEntryAdmission::Absent => panic!("recursive artifact must be present"),
        };
        let entries = graph.into_entries();
        assert_eq!(entries.len(), 3, "ta/tb/tc form one retained SCC");
        assert!(
            entries.iter().all(StaticBoundEntry::recursive),
            "every published member must use recursion execution"
        );
        assert!(
            entries.iter().all(|entry| !entry.has_native_resume()),
            "a fused SCC outside typed-hot admission must not publish native resume"
        );
        let names: BTreeSet<_> = entries
            .iter()
            .map(|entry| entry.function().as_str())
            .collect();
        assert_eq!(names, BTreeSet::from(["ta", "tb", "tc"]));

        let context_addresses: BTreeSet<_> = entries
            .iter()
            .map(|entry| entry.code_ctx() as usize)
            .collect();
        let mut shared_body_context = None;
        for entry in &entries {
            assert_eq!(
                entry
                    .scc_group()
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<BTreeSet<_>>(),
                BTreeSet::from(["ta", "tb", "tc"])
            );
            let code = unsafe { &*entry.code_ctx() };
            let locals =
                unsafe { std::slice::from_raw_parts(code.local_contexts, code.local_contexts_len) };
            assert_eq!(locals.len(), 1, "each SCC wrapper binds the shared body");
            assert_eq!(
                shared_body_context.get_or_insert(locals[0]),
                &locals[0],
                "every recursive entry must bind the same generation-local body"
            );
            assert!(
                !context_addresses.contains(&locals[0]),
                "the shared internal body must have its own code context"
            );
        }
        let body = unsafe {
            &*(shared_body_context.expect("shared body context")
                as *const crate::context::JitCodeCtx)
        };
        assert_eq!(body.local_contexts_len, 0);
        assert!(
            Arc::strong_count(&epoch) > 1,
            "the bound graph must retain its exact generation epoch"
        );
        drop(entries);
        assert_eq!(
            Arc::strong_count(&epoch),
            1,
            "dropping an epoch publication must release the complete context group"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_generation_staging_and_replacement_are_candidate_fallback() {
        let bif_table = BifTable::new();
        let bif = static_bif_abi_fingerprint(&bif_table).expect("dense BIF table");
        let (module, registration, function, arity) = fixture_artifact(bif, "rec_mutual", "mf", 1);
        let owner = activate(module);
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &provider(bif))
                .expect("reload catalog validates");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::default());

        assert!(matches!(
            catalog.bind_entry(
                &owner,
                None,
                &function,
                arity,
                &bif_table,
                Arc::clone(&epoch),
            ),
            StaticEntryAdmission::CandidateFallback(CandidateFallback::Generation {
                current: None,
                ..
            })
        ));

        let replacement_source = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "delete_reload_target_v2",
            ))
            .expect("replacement fixture parses"),
            &bif_table,
        )
        .expect("replacement fixture lowers");
        assert!(matches!(
            catalog.bind_entry(
                &owner,
                Some(&replacement_source),
                &function,
                arity,
                &bif_table,
                epoch,
            ),
            StaticEntryAdmission::CandidateFallback(CandidateFallback::Generation {
                current: Some(current),
                ..
            }) if current
                == match replacement_source.metadata.source_identity {
                    BeamSourceIdentity::RawBeam(beam) => beam,
                    BeamSourceIdentity::Synthetic => unreachable!(),
                }
        ));
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn nonrecursive_multidefinition_root_remains_typed_fallback() {
        let bif_table = BifTable::new();
        let bif = static_bif_abi_fingerprint(&bif_table).expect("dense BIF table");
        let (module, registration, function, arity) =
            fixture_artifact(bif, "trace_events", "call_add", 2);
        let owner = activate(module);
        let module = owner.module();
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &provider(bif))
                .expect("local-call catalog validates");

        assert!(matches!(
            catalog.bind_entry(
                &owner,
                Some(module),
                &function,
                arity,
                &bif_table,
                Arc::new(dreamvm_interp::CodeLoadEpoch::default()),
            ),
            StaticEntryAdmission::NonNative(StaticEntryFallback::LocalContextGraph { .. })
        ));
    }
}
