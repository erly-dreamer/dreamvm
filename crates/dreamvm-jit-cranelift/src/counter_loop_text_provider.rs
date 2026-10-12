//! Exact prepared scoped whole-counter-loop product.
#![cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "scoped counter-loop runtime invocation is being wired"
    )
)]
use super::*;
use crate::execution_word_lowering::{
    counter_loop::{CounterLoopDraft, emit_prepared_counter_loop_definitions, lower_counter_loop},
    counter_loop_entry_adapter::counter_loop_provider_layout_fingerprint,
};
use dreamvm_native_code::{AbiVersion, Fingerprint};
use dreamvm_native_statepoint::{CounterLoopPlan, CounterLoopRejection};

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopTextProviderError {
    #[error("counter-loop source preparation refused: {0}")]
    Source(CounterLoopRejection),
    #[error("counter-loop artifact control storage refused")]
    Storage,
    #[error("counter-loop persistent key or prepared closure refused")]
    Key,
    #[error("counter-loop exact producer commitment differs")]
    Commitment,
    #[error("counter-loop machine object emission or inspection refused")]
    Artifact,
}

pub(crate) struct PreparedCounterLoopArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    draft: CounterLoopDraft,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    thunk: NativeFunctionIdentity,
}

pub(crate) struct EmittedCounterLoopTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) packet: CounterLoopPlan,
}

impl PreparedCounterLoopArtifactBuild {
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
    ) -> Result<Self, CounterLoopTextProviderError> {
        use CounterLoopTextProviderError as Error;

        let subtract_bif = bif_table.lookup("erlang", "-", 2).ok_or(Error::Key)?;
        let draft = lower_counter_loop(module, head, subtract_bif).map_err(|error| match error {
            crate::execution_word_lowering::counter_loop::CounterLoopLoweringError::Source(
                rejection,
            ) => Error::Source(rejection),
            crate::execution_word_lowering::counter_loop::CounterLoopLoweringError::Storage => {
                Error::Storage
            }
            crate::execution_word_lowering::counter_loop::CounterLoopLoweringError::Semantic
            | crate::execution_word_lowering::counter_loop::CounterLoopLoweringError::SubtractBif
            | crate::execution_word_lowering::counter_loop::CounterLoopLoweringError::ReceiptMismatch { .. } => {
                Error::Source(CounterLoopRejection::Semantic)
            }
        })?;
        draft
            .verify_source_receipts(module)
            .map_err(|_| Error::Source(CounterLoopRejection::Semantic))?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::ScopedCounterLoopAbi32;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 4, 1, 1, 2, 2, 2, 2);
        let layout = counter_loop_provider_layout_fingerprint();
        let key = PersistentArtifactKey::try_new_scoped_counter_loop(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*draft.plan().fingerprint()),
            layout,
        )
        .map_err(|_| Error::Key)?;
        let entry =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedCounterLoopEntry);
        let body =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedCounterLoopBody);
        let thunk = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedCounterLoopCallExtThunk,
        );
        let mut definitions = BTreeMap::new();
        for (identity, linkage, target, recipe) in [
            (
                entry,
                ArtifactConsumerLinkage::CatalogEntry,
                Some(body),
                ArtifactEmissionRecipe::CounterLoopEntry {
                    entry_label: head.entry.0,
                    body,
                },
            ),
            (
                body,
                ArtifactConsumerLinkage::InternalBody,
                Some(thunk),
                ArtifactEmissionRecipe::CounterLoopBody {
                    entry_label: head.entry.0,
                    call_ext_thunk: thunk,
                },
            ),
            (
                thunk,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::CounterLoopCallExtThunk {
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
    ) -> Result<EmittedCounterLoopTextArtifact, CounterLoopTextProviderError> {
        use CounterLoopTextProviderError as Error;

        let Self {
            prepared,
            key,
            draft,
            entry,
            body,
            thunk,
        } = self;
        if key
            .scoped_counter_loop_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*draft.plan().fingerprint()),
                counter_loop_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let plan = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let _arena =
            ArtifactModuleBindingArena::declare(&mut object, &plan).map_err(|_| Error::Key)?;
        let packet = emit_prepared_counter_loop_definitions(
            &mut object,
            draft,
            &plan.definitions[&entry].symbol,
            &plan.definitions[&body].symbol,
            &plan.definitions[&thunk].symbol,
            AbiVersion::new(3, 2),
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
        Ok(EmittedCounterLoopTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            packet,
        })
    }
}
