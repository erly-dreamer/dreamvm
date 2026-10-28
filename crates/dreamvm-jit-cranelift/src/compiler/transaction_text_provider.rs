//! Prepared transaction graph joined to exact source and interpreter costs.

use super::*;
use crate::execution_word_lowering::{
    transaction_control::{TransactionSourceCosts, lower_transaction_frontiers},
    transaction_entry_adapter::{
        emit_transaction_entry_adapter, emit_transaction_operation_thunk,
        transaction_provider_layout_fingerprint,
    },
};
use dreamvm_native_statepoint::{TransactionPlan, prepare_transaction_plan};

#[derive(Debug, thiserror::Error)]
pub(crate) enum TransactionTextProviderError {
    #[error("transaction source or cost preparation refused")]
    Source,
    #[error("transaction persistent key or binding refused")]
    Key,
    #[error("transaction control storage refused")]
    Storage,
    #[error("transaction machine object emission or inspection refused")]
    Artifact,
    #[error("transaction producer commitment differs")]
    Commitment,
}

pub(crate) struct PreparedTransactionTextArtifactBuild {
    pub(crate) prepared: PreparedTextArtifactBuild,
    pub(crate) key: PersistentArtifactKey,
    pub(crate) plan: TransactionPlan,
    pub(crate) costs: TransactionSourceCosts,
    pub(crate) entry: NativeFunctionIdentity,
    pub(crate) body: NativeFunctionIdentity,
    pub(crate) thunk: NativeFunctionIdentity,
}

impl PreparedTransactionTextArtifactBuild {
    pub(crate) fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }

    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        (
            self.plan.sites()[self.plan.entry() as usize]
                .source
                .offset
                .index(),
            self.plan.execution().function.arity,
        )
    }

    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, TransactionTextProviderError> {
        use TransactionTextProviderError as Error;
        let plan = prepare_transaction_plan(module, head).map_err(|_| Error::Source)?;
        let costs =
            TransactionSourceCosts::join(module, &plan, bif_table).map_err(|_| Error::Source)?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::ScopedTransactionAbi35;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 5, 1, 1, 2, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_scoped_transaction(
            module.metadata.source_identity,
            dimensions,
            costs.fingerprint(&plan),
            transaction_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;
        let entry =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedTransactionEntry);
        let body =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ScopedTransactionBody);
        let thunk = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ScopedTransactionOperationThunk,
        );
        let mut definitions = BTreeMap::new();
        for (identity, linkage, target, recipe) in [
            (
                entry,
                ArtifactConsumerLinkage::CatalogEntry,
                Some(body),
                ArtifactEmissionRecipe::TransactionEntry {
                    entry_label: head.entry.0,
                    body,
                },
            ),
            (
                body,
                ArtifactConsumerLinkage::InternalBody,
                Some(thunk),
                ArtifactEmissionRecipe::TransactionBody {
                    entry_label: head.entry.0,
                    thunk,
                },
            ),
            (
                thunk,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::TransactionThunk {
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
            plan,
            costs,
            entry,
            body,
            thunk,
        })
    }
}

/// The incomplete emitted graph is inspection data until loader and service qualification.
pub(crate) struct EmittedTransactionTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) proof: TransactionObjectProof,
    pub(crate) plan: TransactionPlan,
    pub(crate) costs: TransactionSourceCosts,
}

/// Private proof that the exact inspected bytes came from the verified producer.
pub(crate) struct TransactionObjectProof {
    key: dreamvm_native_code::ArtifactKeyDigest,
    object: dreamvm_native_code::Fingerprint,
}

impl TransactionObjectProof {
    pub(crate) fn matches(&self, artifact: &StaticModuleArtifact) -> bool {
        use sha2::{Digest, Sha256};
        self.key == artifact.manifest.key().digest()
            && self.object
                == dreamvm_native_code::Fingerprint::new(Sha256::digest(&artifact.object).into())
    }

    pub(crate) fn commitment(
        self,
    ) -> (
        dreamvm_native_code::ArtifactKeyDigest,
        dreamvm_native_code::Fingerprint,
    ) {
        (self.key, self.object)
    }
}

impl PreparedTransactionTextArtifactBuild {
    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedTransactionTextArtifact, TransactionTextProviderError> {
        use TransactionTextProviderError as Error;
        let Self {
            prepared,
            key,
            plan,
            costs,
            entry,
            body,
            thunk,
        } = self;
        if key
            .scoped_transaction_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                costs.fingerprint(&plan),
                transaction_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let consumer = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let arena =
            ArtifactModuleBindingArena::declare(&mut object, &consumer).map_err(|_| Error::Key)?;
        let thunk_id =
            emit_transaction_operation_thunk(&mut object, &consumer.definitions[&thunk].symbol)
                .map_err(|_| Error::Artifact)?;
        let mut draft = lower_transaction_frontiers(&mut object, &plan, &costs, thunk_id)
            .map_err(|_| Error::Source)?;
        draft
            .verify_calls(&plan, &costs)
            .map_err(|_| Error::Source)?;
        let body_id = arena.definitions.get(&body).ok_or(Error::Key)?.func_id;
        let mut entry = emit_transaction_entry_adapter(
            &mut object,
            body_id,
            &consumer.definitions[&entry].symbol,
        )
        .map_err(|_| Error::Artifact)?;
        object
            .define_function(body_id, &mut draft.context)
            .map_err(|_| Error::Artifact)?;
        entry.verify().map_err(|_| Error::Artifact)?;
        object
            .define_function(entry.function, &mut entry.context)
            .map_err(|_| Error::Artifact)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact)?;
        let inspected = inspect_artifact_module_object(&bytes, &consumer, &BTreeMap::new())
            .map_err(|_| Error::Artifact)?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &consumer, &inspected)
            .map_err(|_| Error::Artifact)?;
        use sha2::{Digest, Sha256};
        let proof = TransactionObjectProof {
            key: key.digest(),
            object: dreamvm_native_code::Fingerprint::new(Sha256::digest(&bytes).into()),
        };
        Ok(EmittedTransactionTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            proof,
            plan,
            costs,
        })
    }
}
