//! Prepared ABI 3.1 generated counter-loop product, without runtime authority.
#![cfg_attr(
    not(test),
    allow(dead_code, reason = "ABI 3.1 counter-loop product remains inactive")
)]

use super::*;
use crate::execution_word_lowering::{
    counter_loop::{CounterLoopDraft, emit_prepared_counter_loop_definitions, lower_counter_loop},
    counter_loop_entry_adapter::counter_loop_provider_layout_fingerprint,
};
use dreamvm_interp::NativeCounterLoopBifBinding;
use dreamvm_native_code::Fingerprint;
use dreamvm_native_statepoint::{
    CounterLoopPlan, CounterLoopSiteRole, prepare_counter_loop_plan,
};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopTextProviderError {
    #[error("counter-loop source preparation refused: {0}")]
    Source(dreamvm_native_statepoint::CounterLoopRejection),
    #[error("counter-loop source does not bind the selected counters:add/3 row")]
    Bif,
    #[error("counter-loop artifact control storage refused")]
    Storage,
    #[error("counter-loop persistent key or prepared closure refused")]
    Key,
    #[error("counter-loop exact producer commitment differs")]
    Commitment,
    #[error("counter-loop machine object emission or inspection refused")]
    Artifact,
}

/// Stable source and selected loaded-row packet retained beside the text.
pub(crate) struct CounterLoopArtifactPacket {
    pub(crate) plan: CounterLoopPlan,
    pub(crate) bif: NativeCounterLoopBifBinding,
    pub(crate) commitment: Fingerprint,
}

pub(crate) struct PreparedCounterLoopTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    draft: CounterLoopDraft,
    bif: NativeCounterLoopBifBinding,
    commitment: Fingerprint,
    entry_ip: usize,
    arity: u32,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    thunk: NativeFunctionIdentity,
}

pub(crate) struct EmittedCounterLoopTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) packet: CounterLoopArtifactPacket,
}

impl PreparedCounterLoopTextArtifactBuild {
    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        (self.entry_ip, self.arity)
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

        let plan = prepare_counter_loop_plan(module, head).map_err(Error::Source)?;
        let entry_ip = module.label_offsets.get(&head.entry).copied().ok_or(Error::Key)?;
        let source_call = match module.instructions.get(
            plan.site(CounterLoopSiteRole::CounterCall).offset.index(),
        ) {
            Some(Instruction::CallExt { arity: 3, dest })
                if dest.arity == 3
                    && module.atom(dest.module).map(Atom::as_str) == Some("counters")
                    && module.atom(dest.function).map(Atom::as_str) == Some("add") =>
            {
                dest.bif_ref().ok_or(Error::Bif)?
            }
            _ => return Err(Error::Bif),
        };
        let bif = NativeCounterLoopBifBinding::from_table(bif_table, source_call)
            .ok_or(Error::Bif)?;
        let draft = lower_counter_loop(plan).map_err(|_| Error::Artifact)?;

        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)
            .map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::ScopedTermControlCounterLoopAbi31;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 4, 1, 1, 2, 2, 2, 2);
        let plan_commitment = counter_loop_plan_commitment(draft.plan().fingerprint(), bif);
        let key = PersistentArtifactKey::try_new_scoped_term_counter_loop(
            module.metadata.source_identity,
            dimensions,
            plan_commitment,
            counter_loop_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;

        let entry = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedTermCounterLoopEntry,
        );
        let body = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedTermCounterLoopBody,
        );
        let thunk = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedTermCounterLoopOperationThunk,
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
                    thunk,
                },
            ),
            (
                thunk,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::CounterLoopThunk {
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
            bif,
            commitment: plan_commitment,
            entry_ip,
            arity: head.arity,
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
            bif,
            commitment,
            entry_ip: _,
            arity: _,
            entry,
            body,
            thunk,
        } = self;
        let expected_plan = counter_loop_plan_commitment(draft.plan().fingerprint(), bif);
        if commitment != expected_plan {
            return Err(Error::Commitment);
        }
        if key.scoped_term_counter_loop_fingerprints().map_err(|_| Error::Key)?
            != (commitment, counter_loop_provider_layout_fingerprint())
        {
            return Err(Error::Commitment);
        }
        let consumer = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let _arena = ArtifactModuleBindingArena::declare(&mut object, &consumer)
            .map_err(|_| Error::Key)?;
        let source_plan = emit_prepared_counter_loop_definitions(
            &mut object,
            draft,
            &consumer.definitions[&entry].symbol,
            &consumer.definitions[&body].symbol,
            &consumer.definitions[&thunk].symbol,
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
        Ok(EmittedCounterLoopTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            packet: CounterLoopArtifactPacket {
                plan: source_plan,
                bif,
                commitment,
            },
        })
    }
}

pub(crate) fn counter_loop_plan_commitment(
    source_plan: &[u8; 32],
    bif: NativeCounterLoopBifBinding,
) -> Fingerprint {
    let mut digest = Sha256::new();
    digest.update(b"DREAM.abi31.counter-loop.selected-plan.v1\0");
    digest.update(source_plan);
    digest.update(bif.bif_index().to_le_bytes());
    digest.update(bif.table_abi().as_bytes());
    digest.update(bif.row_commitment());
    Fingerprint::new(digest.finalize().into())
}
