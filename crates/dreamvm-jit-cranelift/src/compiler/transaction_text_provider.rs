//! Prepared transaction graph joined to exact source and interpreter costs.

use super::*;
use crate::execution_word_lowering::{
    transaction_control::TransactionSourceCosts,
    transaction_entry_adapter::transaction_provider_layout_fingerprint,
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
