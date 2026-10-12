//! Concrete object producer for the ABI 3.4 borrowed-loop product.
use super::*;
use crate::execution_word_lowering::borrowed_loop_body::emit_bound_borrowed_loop_definitions;
use crate::execution_word_lowering::borrowed_loop_entry_adapter::{
    borrowed_loop_provider_layout_fingerprint,
};
use crate::execution_word_lowering::borrowed_loop::{
    BorrowedLoopLoweringError, prepare_borrowed_loop_sources,
};
use dreamvm_native_code::Fingerprint;
use dreamvm_native_statepoint::BorrowedLoopPlan;

#[derive(Debug, thiserror::Error)]
pub(crate) enum BorrowedLoopTextProviderError {
    #[error("borrowed-loop source preparation refused: {0}")]
    Source(#[from] BorrowedLoopLoweringError),
    #[error("borrowed-loop persistent key refused")]
    Key,
    #[error("borrowed-loop prepared definition graph refused")]
    Prepared,
    #[error("borrowed-loop source or layout commitment differs")]
    Commitment,
    #[error("borrowed-loop object emission or inspection refused")]
    Artifact,
}

pub(crate) struct PreparedBorrowedLoopTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    plan: BorrowedLoopPlan,
    entry_shape: (usize, u32),
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    boundary: NativeFunctionIdentity,
}

pub(crate) struct EmittedBorrowedLoopTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) plan: BorrowedLoopPlan,
}

impl PreparedBorrowedLoopTextArtifactBuild {
    pub(crate) fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }

    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        self.entry_shape
    }

    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, BorrowedLoopTextProviderError> {
        use BorrowedLoopTextProviderError as Error;
        let plan = prepare_borrowed_loop_sources(module, head, bif_table)?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)
            .map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::BorrowedNativeLoopAbi34;
        dimensions.schemas = ArtifactSchemaVersions::new(
            ARTIFACT_MANIFEST_ENCODING_VERSION,
            4,
            1,
            1,
            2,
            2,
            2,
            2,
        );
        let layout = borrowed_loop_provider_layout_fingerprint();
        let key = PersistentArtifactKey::try_new_borrowed_native_loop(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*plan.fingerprint()),
            layout,
        )
        .map_err(|_| Error::Key)?;
        let entry = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::BorrowedNativeLoopEntry,
        );
        let body = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::BorrowedNativeLoopBody,
        );
        let boundary = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::BorrowedNativeLoopCallExtBoundary,
        );
        let definitions = [
            ArtifactConsumerDefinition {
                identity: entry,
                symbol: ArtifactFunctionSymbol::new(key.digest(), entry).linker_name(),
                linkage: ArtifactConsumerLinkage::CatalogEntry,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: vec![ArtifactLocalBinding {
                    ordinal: 0,
                    target: body,
                }],
                recipe: ArtifactEmissionRecipe::BorrowedLoopEntry {
                    entry_label: head.entry.0,
                    body,
                },
            },
            ArtifactConsumerDefinition {
                identity: body,
                symbol: ArtifactFunctionSymbol::new(key.digest(), body).linker_name(),
                linkage: ArtifactConsumerLinkage::InternalBody,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: vec![ArtifactLocalBinding {
                    ordinal: 0,
                    target: boundary,
                }],
                recipe: ArtifactEmissionRecipe::BorrowedLoopBody {
                    entry_label: head.entry.0,
                    boundary,
                },
            },
            ArtifactConsumerDefinition {
                identity: boundary,
                symbol: ArtifactFunctionSymbol::new(key.digest(), boundary).linker_name(),
                linkage: ArtifactConsumerLinkage::InternalBody,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: Vec::new(),
                recipe: ArtifactEmissionRecipe::BorrowedLoopBoundary {
                    entry_label: head.entry.0,
                },
            },
        ]
        .into_iter()
        .map(|definition| (definition.identity, definition))
        .collect();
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
        .map_err(|_| Error::Prepared)?;
        let entry_shape = (
            module
                .label_offsets
                .get(&head.entry)
                .copied()
                .ok_or(Error::Prepared)?,
            head.arity,
        );
        Ok(Self {
            prepared,
            key,
            plan,
            entry_shape,
            entry,
            body,
            boundary,
        })
    }

    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedBorrowedLoopTextArtifact, BorrowedLoopTextProviderError> {
        use BorrowedLoopTextProviderError as Error;
        let Self {
            prepared,
            key,
            plan,
            entry_shape: _,
            entry,
            body,
            boundary,
        } = self;
        if key
            .borrowed_native_loop_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*plan.fingerprint()),
                borrowed_loop_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let consumer = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Prepared)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let _arena = ArtifactModuleBindingArena::declare(&mut object, &consumer)
            .map_err(|_| Error::Prepared)?;
        let emitted_plan = emit_bound_borrowed_loop_definitions(
            &mut object,
            plan,
            &consumer.definitions[&entry].symbol,
            &consumer.definitions[&body].symbol,
            &consumer.definitions[&boundary].symbol,
        )
        .map_err(|_| Error::Artifact)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact)?;
        let inspected = inspect_artifact_module_object(&bytes, &consumer, &BTreeMap::new())
            .map_err(|_| Error::Artifact)?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &consumer, &inspected)
            .map_err(|_| Error::Artifact)?;
        Ok(EmittedBorrowedLoopTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            plan: emitted_plan,
        })
    }
}
