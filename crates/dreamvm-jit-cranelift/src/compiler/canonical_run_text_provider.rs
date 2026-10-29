//! Canonical run producer joined to independent completed-function inspection.

use super::*;
use crate::execution_word_lowering::{
    canonical_run_body::lower_canonical_run,
    canonical_run_control::{CanonicalRunSource, canonical_run_sources, source_fingerprint},
    canonical_run_entry_adapter::canonical_run_provider_layout_fingerprint,
    canonical_run_verify::verify_completed_canonical_run,
};
use dreamvm_native_statepoint::{TransactionPlan, prepare_transaction_plan};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub(crate) enum CanonicalRunTextProviderError {
    #[error("canonical run source or control refused")]
    Source,
    #[error("canonical run persistent identity or binding refused")]
    Key,
    #[error("canonical run completed-function audit refused")]
    Verification,
    #[error("canonical run object emission or inspection refused")]
    Artifact,
}

pub(crate) struct PreparedCanonicalRunTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    plan: TransactionPlan,
    sources: Box<[CanonicalRunSource]>,
    entry: NativeFunctionIdentity,
}

impl PreparedCanonicalRunTextArtifactBuild {
    pub(crate) fn key(&self) -> &PersistentArtifactKey { &self.key }

    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        (self.plan.sites()[self.plan.entry() as usize].source.offset.index(), self.plan.execution().function.arity)
    }

    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, CanonicalRunTextProviderError> {
        use CanonicalRunTextProviderError as Error;
        let plan = prepare_transaction_plan(module, head).map_err(|_| Error::Source)?;
        let sources = canonical_run_sources(module, &plan, bif_table).map_err(|_| Error::Source)?.into_boxed_slice();
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::CanonicalRunAbi36;
        dimensions.schemas = ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 6, 1, 1, 2, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_canonical_run(
            module.metadata.source_identity, dimensions, source_fingerprint(&plan, &sources),
            canonical_run_provider_layout_fingerprint(),
        ).map_err(|_| Error::Key)?;
        let entry = NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::CanonicalRunEntry);
        let mut definitions = BTreeMap::new();
        definitions.insert(entry, ArtifactConsumerDefinition {
            identity: entry,
            symbol: ArtifactFunctionSymbol::new(key.digest(), entry).linker_name(),
            linkage: ArtifactConsumerLinkage::CatalogEntry,
            calling_convention: ArtifactCallConvention::Standard,
            local_bindings: Vec::new(),
            recipe: ArtifactEmissionRecipe::CanonicalRunEntry { entry_label: head.entry.0 },
        });
        let rejected_entries = module.functions.iter().filter(|function| function.entry != head.entry)
            .map(|function| function.entry.0).collect();
        let prepared = PreparedTextArtifactBuild::try_new(ArtifactConsumerPlan {
            artifact_key: ArtifactPlanKey::Persistent(Box::new(key.clone())), definitions, rejected_entries,
        }).map_err(|_| Error::Key)?;
        Ok(Self { prepared, key, plan, sources, entry })
    }
}

/// Verified text and the immutable source facts used to bind it.
pub(crate) struct EmittedCanonicalRunTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) proof: CanonicalRunObjectProof,
    pub(crate) plan: TransactionPlan,
    pub(crate) sources: Box<[CanonicalRunSource]>,
}

/// The actual inspected object is tied to its verified CLIF and persistent key.
pub(crate) struct CanonicalRunObjectProof {
    key: dreamvm_native_code::ArtifactKeyDigest,
    object: dreamvm_native_code::Fingerprint,
}

impl CanonicalRunObjectProof {
    pub(crate) fn matches(&self, artifact: &StaticModuleArtifact) -> bool {
        self.key == artifact.manifest.key().digest()
            && self.object == dreamvm_native_code::Fingerprint::new(Sha256::digest(&artifact.object).into())
    }
    pub(crate) fn commitment(self) -> (dreamvm_native_code::ArtifactKeyDigest, dreamvm_native_code::Fingerprint) {
        (self.key, self.object)
    }
}

impl PreparedCanonicalRunTextArtifactBuild {
    pub(crate) fn emit(
        self,
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        max_object_bytes: usize,
    ) -> Result<EmittedCanonicalRunTextArtifact, CanonicalRunTextProviderError> {
        use CanonicalRunTextProviderError as Error;
        let Self { prepared, key, plan, sources, entry } = self;
        let expected = (source_fingerprint(&plan, &sources), canonical_run_provider_layout_fingerprint());
        if key.canonical_run_fingerprints().map_err(|_| Error::Key)? != expected { return Err(Error::Key); }
        let consumer = prepared.into_consumer_for_key(&key).map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let arena = ArtifactModuleBindingArena::declare(&mut object, &consumer).map_err(|_| Error::Key)?;
        let mut draft = lower_canonical_run(&mut object, &sources);
        let proof = verify_completed_canonical_run(&draft.context.func, module, head, bif_table, expected.0)
            .ok_or(Error::Verification)?;
        if !proof.matches(&draft.context.func, expected.0) { return Err(Error::Verification); }
        arena.validate_completed_clif(entry, &draft.context.func).map_err(|_| Error::Verification)?;
        let id = arena.definitions.get(&entry).ok_or(Error::Key)?.func_id;
        object.define_function(id, &mut draft.context).map_err(|_| Error::Artifact)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact)?;
        let inspected = inspect_artifact_module_object(&bytes, &consumer, &BTreeMap::new()).map_err(|_| Error::Artifact)?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &consumer, &inspected).map_err(|_| Error::Artifact)?;
        let proof = CanonicalRunObjectProof { key: key.digest(), object: dreamvm_native_code::Fingerprint::new(Sha256::digest(&bytes).into()) };
        Ok(EmittedCanonicalRunTextArtifact { artifact: StaticModuleArtifact { object: bytes, manifest }, proof, plan, sources })
    }
}
