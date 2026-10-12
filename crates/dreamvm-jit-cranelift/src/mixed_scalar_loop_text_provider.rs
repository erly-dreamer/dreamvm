//! Prepared object producer for the mixed Small and canonical CallExt loop.
//!
//! Preparation retains the exact source plan and generated contexts. Emission
//! binds only the three-role local object graph selected by that plan.

use super::*;
use crate::execution_word_lowering::{
    mixed_scalar_loop::{
        MixedScalarLoopDraft, MixedScalarLoopLoweringError,
        emit_prepared_mixed_scalar_loop_definitions, lower_mixed_scalar_loop,
    },
    mixed_scalar_loop_entry_adapter::mixed_scalar_loop_provider_layout_fingerprint,
};
use dreamvm_native_code::Fingerprint;
use dreamvm_native_statepoint::MixedScalarLoopPlan;

#[derive(Debug, thiserror::Error)]
pub(crate) enum MixedScalarLoopTextProviderError {
    #[error("mixed scalar loop source preparation refused: {0}")]
    Source(#[from] MixedScalarLoopLoweringError),
    #[error("mixed scalar loop entry/body/thunk lowering refused: {0:?}")]
    Emission(MixedScalarLoopLoweringError),
    #[error("mixed scalar loop artifact storage refused")]
    Storage,
    #[error("mixed scalar loop persistent key or prepared closure refused")]
    Key,
    #[error("mixed scalar loop producer commitment differs")]
    Commitment,
    #[error("mixed scalar loop artifact stage refused: {0}")]
    Artifact(&'static str),
}

pub(crate) struct PreparedMixedScalarLoopTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    draft: MixedScalarLoopDraft,
    entry_ip: usize,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    thunk: NativeFunctionIdentity,
}

pub(crate) struct EmittedMixedScalarLoopTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) packet: MixedScalarLoopPlan,
}

impl PreparedMixedScalarLoopTextArtifactBuild {
    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        (
            self.entry_ip,
            self.draft.plan().term_control().execution().function.arity,
        )
    }

    pub(crate) fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }

    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, MixedScalarLoopTextProviderError> {
        use MixedScalarLoopTextProviderError as Error;

        let draft = lower_mixed_scalar_loop(module, head, bif_table)?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::MixedScalarCallExtAbi33;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 4, 1, 1, 2, 2, 2, 2);
        let entry_ip = *module.label_offsets.get(&head.entry).ok_or(Error::Key)?;
        let key = PersistentArtifactKey::try_new_mixed_scalar_call_ext(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*draft.plan().fingerprint()),
            mixed_scalar_loop_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;
        let entry =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::MixedScalarCallExtEntry);
        let body =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::MixedScalarCallExtBody);
        let thunk =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::MixedScalarCallExtThunk);
        let mut definitions = BTreeMap::new();
        for (identity, linkage, target, recipe) in [
            (
                entry,
                ArtifactConsumerLinkage::CatalogEntry,
                Some(body),
                ArtifactEmissionRecipe::MixedScalarEntry {
                    entry_label: head.entry.0,
                    body,
                },
            ),
            (
                body,
                ArtifactConsumerLinkage::InternalBody,
                Some(thunk),
                ArtifactEmissionRecipe::MixedScalarBody {
                    entry_label: head.entry.0,
                    thunk,
                },
            ),
            (
                thunk,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::MixedScalarThunk {
                    entry_label: head.entry.0,
                },
            ),
        ] {
            let mut local_bindings = Vec::new();
            if let Some(target) = target {
                local_bindings
                    .try_reserve_exact(1)
                    .map_err(|_| Error::Storage)?;
                local_bindings.push(ArtifactLocalBinding { ordinal: 0, target });
            }
            definitions.insert(
                identity,
                ArtifactConsumerDefinition {
                    identity,
                    symbol: ArtifactFunctionSymbol::new(key.digest(), identity).linker_name(),
                    linkage,
                    calling_convention: ArtifactCallConvention::Standard,
                    local_bindings,
                    recipe,
                },
            );
        }
        let rejected_entries = module
            .functions
            .iter()
            .filter(|function| function.entry != head.entry)
            .map(|function| function.entry.0)
            .collect();
        let prepared = PreparedTextArtifactBuild::try_new(ArtifactConsumerPlan {
            artifact_key: ArtifactPlanKey::Persistent(Box::new(key.clone())),
            definitions,
            rejected_entries,
        })
        .map_err(|_| Error::Key)?;
        Ok(Self {
            prepared,
            key,
            draft,
            entry_ip,
            entry,
            body,
            thunk,
        })
    }

    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedMixedScalarLoopTextArtifact, MixedScalarLoopTextProviderError> {
        use MixedScalarLoopTextProviderError as Error;
        let Self {
            prepared,
            key,
            draft,
            entry_ip: _,
            entry,
            body,
            thunk,
        } = self;
        if key
            .mixed_scalar_call_ext_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*draft.plan().fingerprint()),
                mixed_scalar_loop_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let plan = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key)
            .map_err(|_| Error::Artifact("baseline object creation"))?;
        let _arena =
            ArtifactModuleBindingArena::declare(&mut object, &plan).map_err(|_| Error::Key)?;
        let packet = emit_prepared_mixed_scalar_loop_definitions(
            &mut object,
            draft,
            &plan.definitions[&entry].symbol,
            &plan.definitions[&body].symbol,
            &plan.definitions[&thunk].symbol,
        )
        .map_err(Error::Emission)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer
            .finish(emission)
            .map_err(|_| Error::Artifact("bounded object write"))?;
        let inspected = inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new())
            .map_err(|_| Error::Artifact("object and relocation inspection"))?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &plan, &inspected)
            .map_err(|_| Error::Artifact("manifest construction"))?;
        Ok(EmittedMixedScalarLoopTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            packet,
        })
    }
}
