//! Exact prepared scoped term product, without runtime invocation authority.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "scoped term runtime invocation remains inactive")
)]
use super::*;
use crate::execution_word_lowering::{
    term_control::{TermControlDraft, emit_prepared_term_control_definitions, lower_term_control},
    term_entry_adapter::term_provider_layout_fingerprint,
};
use dreamvm_native_code::{AbiVersion, Fingerprint};
use dreamvm_native_statepoint::TermControlPlan;

#[derive(Debug, thiserror::Error)]
pub(crate) enum TermTextProviderError {
    #[error("term source preparation refused: {0}")]
    Source(dreamvm_native_statepoint::TermControlRejection),
    #[error("term artifact control storage refused")]
    Storage,
    #[error("term persistent key or prepared closure refused")]
    Key,
    #[error("term exact producer commitment differs")]
    Commitment,
    #[error("term machine object emission or inspection refused")]
    Artifact,
}

pub(crate) struct PreparedTermTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    draft: TermControlDraft,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    thunk: NativeFunctionIdentity,
}
pub(crate) struct EmittedTermTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) packet: TermControlPlan,
}
impl PreparedTermTextArtifactBuild {
    #[cfg(feature = "scoped-term-control-jit")]
    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        let plan = self.draft.plan();
        (
            plan.sites()[plan.entry() as usize].source.offset.index(),
            plan.execution().function.arity,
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
    ) -> Result<Self, TermTextProviderError> {
        use TermTextProviderError as Error;
        let draft = lower_term_control(module, head).map_err(Error::Source)?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::ScopedTermControlAbi30;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 4, 1, 1, 2, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_scoped_term_control(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*draft.plan().fingerprint()),
            term_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;
        let entry =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedTermControlEntry);
        let body =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedTermControlBody);
        let thunk = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedTermControlOperationThunk,
        );
        let mut definitions = BTreeMap::new();
        for (identity, linkage, target, recipe) in [
            (
                entry,
                ArtifactConsumerLinkage::CatalogEntry,
                Some(body),
                ArtifactEmissionRecipe::TermEntry {
                    entry_label: head.entry.0,
                    body,
                },
            ),
            (
                body,
                ArtifactConsumerLinkage::InternalBody,
                Some(thunk),
                ArtifactEmissionRecipe::TermBody {
                    entry_label: head.entry.0,
                    thunk,
                },
            ),
            (
                thunk,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::TermThunk {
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
            entry,
            body,
            thunk,
        })
    }
    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedTermTextArtifact, TermTextProviderError> {
        use TermTextProviderError as Error;
        let Self {
            prepared,
            key,
            draft,
            entry,
            body,
            thunk,
        } = self;
        if key
            .scoped_term_control_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*draft.plan().fingerprint()),
                term_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let plan = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        // Declare the exact prepared signatures before any generated definition.
        let _arena =
            ArtifactModuleBindingArena::declare(&mut object, &plan).map_err(|_| Error::Key)?;
        let packet = emit_prepared_term_control_definitions(
            &mut object,
            draft,
            &plan.definitions[&entry].symbol,
            &plan.definitions[&body].symbol,
            &plan.definitions[&thunk].symbol,
            AbiVersion::new(3, 0),
        )
        .map_err(|_| Error::Artifact)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact)?;
        let inspected = inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new())
            .map_err(|_| Error::Artifact)?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &plan, &inspected)
            .map_err(|_| Error::Artifact)?;
        Ok(EmittedTermTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            packet,
        })
    }
}
