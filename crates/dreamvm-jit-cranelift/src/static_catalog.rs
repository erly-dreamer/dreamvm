//! Reconciliation and generation-local binding for retained static artifacts.

// Static bindings are scheduler-thread local. Arc matches the existing
// dispatch ownership graph and is not used to move bindings across threads.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::HashMap;
use std::sync::OnceLock;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_native_code::{
    ArtifactKeyDigest, Fingerprint, NativeFunctionIdentity, NativeFunctionRole,
    StaticArtifactRegistration, StaticArtifactValidationError,
};
use dreamvm_term::{AtomIndex, BifRef};
use sha2::{Digest, Sha256};

#[cfg(feature = "unsafe-jit")]
use dreamvm_ir::BeamSourceIdentity;
#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::{CodeCtx, NativeTarget};
#[cfg(feature = "unsafe-jit")]
use std::sync::Arc;

#[cfg(feature = "unsafe-jit")]
use crate::artifact_material::{
    DecodedArtifactMaterial, DecodedArtifactOperand, StaticArtifactMaterialDecodeError,
    decode_static_artifact_material,
};
#[cfg(feature = "unsafe-jit")]
use crate::context::{
    CodeBinding, CodeBindingSpec, LocalContextBinding, MaterialOperand, MaterialRef,
    MaterializationStore, PublishedNativeTarget,
};

type LinkedStaticArtifacts = &'static [&'static StaticArtifactRegistration];

static LINKED_STATIC_ARTIFACTS: OnceLock<LinkedStaticArtifacts> = OnceLock::new();

/// Install the generated executable's retained static-artifact inventory.
///
/// The descriptors are validated before the process-wide immutable reference
/// is made visible to scheduler-local JIT hooks. BIF reconciliation remains
/// per hook because the hook owns the exact table used for native lowering.
///
/// # Errors
///
/// Returns a typed structural or duplicate-source error. Reinstalling a
/// different inventory is rejected.
pub fn install_linked_static_artifacts(
    registrations: LinkedStaticArtifacts,
) -> Result<(), StaticCatalogInstallError> {
    StaticArtifactCatalog::reconcile(registrations, &BifTable::new())?;
    if let Some(installed) = LINKED_STATIC_ARTIFACTS.get() {
        if std::ptr::eq(*installed, registrations) {
            return Ok(());
        }
        return Err(StaticCatalogInstallError::AlreadyInstalled);
    }
    LINKED_STATIC_ARTIFACTS
        .set(registrations)
        .map_err(|_| StaticCatalogInstallError::AlreadyInstalled)
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn linked_static_artifacts() -> LinkedStaticArtifacts {
    LINKED_STATIC_ARTIFACTS.get().copied().unwrap_or(&[])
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
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM_STATIC_BIF_ABI_V1");
    hasher.update((table.total_len() as u64).to_le_bytes());
    for index in 0..table.total_len() {
        let bif = BifRef::new(index as u32);
        let entry = table
            .entry_view(bif)
            .ok_or(StaticBifInventoryError::MissingDenseEntry { index })?;
        hasher.update((index as u64).to_le_bytes());
        hash_string(&mut hasher, entry.module);
        hash_string(&mut hasher, entry.function);
        hasher.update(entry.arity.to_le_bytes());
        hash_optional_string(&mut hasher, entry.capability);
        hash_string(&mut hasher, entry.native_impl);
        hash_string(&mut hasher, entry.origin);
        hasher.update([u8::from(
            table.lookup(entry.module, entry.function, entry.arity) == Some(bif),
        )]);
        hasher.update([u8::from(table.bif_may_trap(bif))]);
        hasher.update([u8::from(table.requires_wrapper(bif))]);
    }
    Ok(Fingerprint::new(hasher.finalize().into()))
}

fn hash_string(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_optional_string(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(value) => {
            hasher.update([1]);
            hash_string(hasher, value);
        }
        None => hasher.update([0]),
    }
}

/// Why the current executable's BIF inventory cannot be fingerprinted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StaticBifInventoryError {
    /// A dense BIF index has no corresponding table row.
    #[error("static BIF table has no entry at dense index {index}")]
    MissingDenseEntry {
        /// Missing dense index.
        index: usize,
    },
}

/// Why the generated executable's retained catalog cannot be installed.
#[derive(Debug, thiserror::Error)]
pub enum StaticCatalogInstallError {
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
    /// The live dense BIF table is structurally invalid.
    #[error(transparent)]
    BifInventory(#[from] StaticBifInventoryError),
    /// A different generated inventory was already installed.
    #[error("a different linked static artifact inventory is already installed")]
    AlreadyInstalled,
}

struct ReconciledArtifact {
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    registration: &'static StaticArtifactRegistration,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    manifest: dreamvm_native_code::ArtifactManifest,
    bif_abi: Result<(), StaticEntryFallback>,
}

/// Validated retained artifacts indexed by exact raw BEAM identity.
pub(crate) struct StaticArtifactCatalog {
    artifacts: HashMap<dreamvm_loader::RawBeamSha256, ReconciledArtifact>,
}

impl StaticArtifactCatalog {
    pub(crate) fn reconcile(
        registrations: LinkedStaticArtifacts,
        bif_table: &BifTable,
    ) -> Result<Self, StaticCatalogInstallError> {
        let live_bif = static_bif_abi_fingerprint(bif_table)?;
        let mut artifacts = HashMap::with_capacity(registrations.len());
        for registration in registrations {
            let validated = registration.validate().map_err(|source| {
                StaticCatalogInstallError::Validation {
                    artifact: registration.artifact(),
                    source,
                }
            })?;
            let beam = validated.manifest().key().beam();
            let expected_bif = validated.manifest().key().dimensions().runtime.bif_abi;
            let bif_abi = if expected_bif == live_bif {
                Ok(())
            } else {
                Err(StaticEntryFallback::BifInventory {
                    expected: expected_bif,
                    actual: live_bif,
                })
            };
            let artifact = ReconciledArtifact {
                registration,
                manifest: validated.manifest().clone(),
                bif_abi,
            };
            if artifacts.insert(beam, artifact).is_some() {
                return Err(StaticCatalogInstallError::DuplicateBeam { beam });
            }
        }
        Ok(Self { artifacts })
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn bind_entry(
        &self,
        module: &DreamModule,
        function: &AtomIndex,
        arity: u32,
        epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
    ) -> StaticEntryAdmission {
        let beam = match module.metadata.source_identity {
            BeamSourceIdentity::RawBeam(beam) => beam,
            BeamSourceIdentity::Synthetic => return StaticEntryAdmission::Absent,
        };
        let Some(artifact) = self.artifacts.get(&beam) else {
            return StaticEntryAdmission::Absent;
        };
        if let Err(reason) = artifact.bif_abi {
            return StaticEntryAdmission::NonNative(reason);
        }
        let Some(function) = module
            .functions
            .iter()
            .find(|candidate| candidate.name == *function && candidate.arity == arity)
        else {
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
        if definition.identity().role() != NativeFunctionRole::Entry {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::UnsupportedRole {
                definition: definition.identity(),
            });
        }
        if !definition.local_contexts().is_empty() {
            return StaticEntryAdmission::NonNative(StaticEntryFallback::LocalContextGraph {
                definition: definition.identity(),
            });
        }
        let ordinal = definition
            .entry_ordinal()
            .expect("catalog definition has an ordinal")
            .get() as usize;
        let descriptor = artifact
            .registration
            .entries()
            .get(ordinal)
            .expect("validated registration has every catalog ordinal");
        let materials = match materialize_definition(artifact, definition.identity()) {
            Ok(materials) => materials,
            Err(reason) => return StaticEntryAdmission::NonNative(reason),
        };
        let binding = CodeBinding::batch(vec![CodeBindingSpec {
            epoch_owner: Some(epoch),
            slot_owners: Vec::new(),
            materials,
            local_contexts: Vec::<LocalContextBinding>::new(),
        }])
        .pop()
        .expect("one static definition has one code binding");
        let target = Arc::new(PublishedNativeTarget::new(
            NativeTarget {
                entry: descriptor.entry(),
                code_ctx: binding.code_ctx().cast::<CodeCtx>(),
            },
            binding,
        ));
        StaticEntryAdmission::Bound(StaticBoundEntry {
            target,
            ext_callable: crate::compiler::static_entry_ext_callable(module, function),
        })
    }
}

/// Typed reason an exact retained artifact stays on bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticEntryFallback {
    /// The linked executable's BIF inventory differs from lowering time.
    BifInventory {
        /// Fingerprint carried by the artifact key.
        expected: Fingerprint,
        /// Fingerprint of the running executable.
        actual: Fingerprint,
    },
    /// The requested MFA is absent from the committed module.
    MissingFunction,
    /// The manifest deliberately carries no native catalog entry.
    NoCatalogEntry,
    /// More than one catalog definition claims one BEAM entry label.
    AmbiguousCatalogEntry,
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
}

#[cfg(feature = "unsafe-jit")]
pub(crate) enum StaticEntryAdmission {
    Absent,
    NonNative(StaticEntryFallback),
    Bound(StaticBoundEntry),
}

#[cfg(feature = "unsafe-jit")]
pub(crate) struct StaticBoundEntry {
    target: Arc<PublishedNativeTarget>,
    ext_callable: bool,
}

#[cfg(feature = "unsafe-jit")]
impl StaticBoundEntry {
    pub(crate) fn code_ptr(&self) -> *const u8 {
        self.target.target.entry as *const () as *const u8
    }

    pub(crate) fn code_ctx(&self) -> *const crate::context::JitCodeCtx {
        self.target.target.code_ctx.cast()
    }

    pub(crate) const fn ext_callable(&self) -> bool {
        self.ext_callable
    }

    pub(crate) fn target(&self) -> Arc<PublishedNativeTarget> {
        Arc::clone(&self.target)
    }
}

#[cfg(feature = "unsafe-jit")]
fn materialize_definition(
    artifact: &ReconciledArtifact,
    identity: NativeFunctionIdentity,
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
        };
        refs.push(is_literal.then_some(material));
    }
    Ok(store)
}

#[cfg(feature = "unsafe-jit")]
fn classify_material_error(_source: &StaticArtifactMaterialDecodeError) -> StaticMaterialFallback {
    StaticMaterialFallback::Decode
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{AtomLowerer, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{
        ArtifactEntryOrdinal, CodeCtx, NativeFrame, PersistentArtifactKey, RuntimeIdentity,
        StaticArtifactRegistrationPlan, StaticEntryDescriptor,
    };

    use super::*;

    extern "C" fn retained_entry(_frame: *mut NativeFrame, _ctx: *const CodeCtx) -> u64 {
        0
    }

    struct TableLowerer<'a>(&'a AtomTable);

    impl AtomLowerer for TableLowerer<'_> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
            self.0.intern(atom.as_str()).expect("test atom interns")
        }
    }

    fn runtime_identity(bif_abi: Fingerprint) -> RuntimeIdentity {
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

    fn artifact(
        bif_abi: Fingerprint,
    ) -> (
        DreamModule,
        &'static StaticArtifactRegistration,
        AtomIndex,
        u32,
    ) {
        let bif_table = BifTable::new();
        let atoms = AtomTable::default();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("arith fixture parses");
        let module = lower(&repr, &TableLowerer(&atoms), &bif_table).expect("arith fixture lowers");
        let key: PersistentArtifactKey = crate::compiler::static_artifact_key(
            module.metadata.source_identity,
            runtime_identity(bif_abi),
        )
        .expect("raw fixture has a persistent key");
        let product = crate::compiler::emit_static_module_artifact(&module, &key, &bif_table)
            .expect("arith artifact emission succeeds")
            .expect("arith has native definitions");
        assert!(
            product
                .manifest()
                .definitions()
                .iter()
                .all(|definition| definition.materials().is_empty()),
            "catalog unit fixture must not need linked material symbols"
        );
        let plan = StaticArtifactRegistrationPlan::from_manifest(product.manifest());
        let entries: &'static [StaticEntryDescriptor] = Box::leak(
            plan.entries()
                .iter()
                .map(|entry| {
                    StaticEntryDescriptor::new(
                        retained_entry,
                        entry.symbol().function(),
                        ArtifactEntryOrdinal::new(entry.ordinal().get()),
                    )
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let manifest: &'static [u8] =
            Box::leak(product.manifest().canonical_bytes().into_boxed_slice());
        let registration = Box::leak(Box::new(StaticArtifactRegistration::new(
            plan.artifact(),
            manifest,
            &[],
            entries,
        )));
        let definition = product
            .manifest()
            .definitions()
            .iter()
            .find(|definition| {
                definition.entry_ordinal().is_some()
                    && definition.identity().role() == NativeFunctionRole::Entry
                    && definition.local_contexts().is_empty()
            })
            .expect("arith has an ordinary independent catalog entry");
        let function = module
            .functions
            .iter()
            .find(|function| function.entry.0 == definition.identity().entry_label())
            .expect("manifest entry maps back to one BEAM function");
        (
            module.clone(),
            registration,
            function.name.clone(),
            function.arity,
        )
    }

    #[test]
    fn catalog_reconciles_exact_bif_inventory_and_keeps_mismatch_typed() {
        let live = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (_, exact, _, _) = artifact(live);
        let exact_catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([exact])), &BifTable::new())
                .expect("exact catalog validates");
        assert!(
            exact_catalog
                .artifacts
                .values()
                .all(|artifact| artifact.bif_abi.is_ok())
        );

        let (_, stale, _, _) = artifact(Fingerprint::new([0x7f; 32]));
        let stale_catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([stale])), &BifTable::new())
                .expect("BIF mismatch is a non-native artifact, not structural corruption");
        assert!(matches!(
            stale_catalog
                .artifacts
                .values()
                .next()
                .expect("one artifact")
                .bif_abi,
            Err(StaticEntryFallback::BifInventory { .. })
        ));
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn exact_entry_binds_and_dispatch_reset_retires_publication() {
        let bif = static_bif_abi_fingerprint(&BifTable::new()).expect("dense BIF table");
        let (module, registration, function, arity) = artifact(bif);
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &BifTable::new())
                .expect("catalog validates");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::default());
        let StaticEntryAdmission::Bound(entry) =
            catalog.bind_entry(&module, &function, arity, Arc::clone(&epoch))
        else {
            panic!("exact ordinary entry must bind")
        };

        let key = (module.name.clone(), function, arity);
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
        let (module, registration, function, arity) = artifact(Fingerprint::new([0x55; 32]));
        let catalog =
            StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])), &BifTable::new())
                .expect("catalog validates");
        assert!(matches!(
            catalog.bind_entry(
                &module,
                &function,
                arity,
                Arc::new(dreamvm_interp::CodeLoadEpoch::default()),
            ),
            StaticEntryAdmission::NonNative(StaticEntryFallback::BifInventory { .. })
        ));

        let bif_table = BifTable::new();
        let atoms = AtomTable::default();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("compare"))
            .expect("different fixture parses");
        let other =
            lower(&repr, &TableLowerer(&atoms), &bif_table).expect("different fixture lowers");
        assert!(matches!(
            catalog.bind_entry(
                &other,
                &other.functions[0].name,
                other.functions[0].arity,
                Arc::new(dreamvm_interp::CodeLoadEpoch::default()),
            ),
            StaticEntryAdmission::Absent
        ));
    }
}
