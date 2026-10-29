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
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    plan: TransactionPlan,
    costs: TransactionSourceCosts,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    thunk: NativeFunctionIdentity,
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
        max_metadata_bytes: u64,
    ) -> Result<Self, TransactionTextProviderError> {
        use TransactionTextProviderError as Error;
        let plan = prepare_transaction_plan(module, head).map_err(|_| Error::Source)?;
        let costs = TransactionSourceCosts::join(module, &plan, bif_table, max_metadata_bytes)
            .map_err(|_| Error::Source)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_proofs_refuse_before_exceeding_metadata_envelope() {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fib"))
            .expect("committed pinned BEAM fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 1
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "fib")
            })
            .expect("real recursive function");
        let plan = prepare_transaction_plan(&module, function).expect("real transaction plan");
        assert!(matches!(
            TransactionSourceCosts::join(&module, &plan, &bifs, 0),
            Err(dreamvm_native_statepoint::TransactionPlanRejection::Storage)
        ));
    }

    #[test]
    fn real_server_projection_terminal_is_verified() {
        if !dreamvm_interp::TRANSACTION_ADVANCES_ADJACENT_PROJECTIONS {
            return;
        }
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/gen_server"))
                .expect("pinned server fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("server source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 6
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "decode_msg")
            })
            .expect("real decode_msg/6");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let prepared = PreparedTransactionTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("source and provider preparation");
        let source = prepared
            .plan
            .sites()
            .iter()
            .enumerate()
            .find_map(|(ordinal, _)| {
                let terminal = prepared
                    .plan
                    .adjacent_tuple_projection_terminal(ordinal as u32)?;
                (terminal - ordinal as u32 == 3).then_some(ordinal as u32)
            })
            .expect("real three-field projection");
        let mut object = baseline_object_module(prepared.key()).expect("baseline object");
        let thunk =
            emit_transaction_operation_thunk(&mut object, "transaction_projection_test_thunk")
                .expect("closed operation thunk");
        let mut draft =
            lower_transaction_frontiers(&mut object, &prepared.plan, &prepared.costs, thunk)
                .expect("source-bound transaction body");
        draft
            .verify_calls(&prepared.plan, &prepared.costs)
            .expect("original terminal proof");
        draft.test_corrupt_projection_terminal(source);
        assert!(
            draft.verify_calls(&prepared.plan, &prepared.costs).is_err(),
            "a changed complete projection target must fail closed"
        );
    }

    #[test]
    fn real_counter_emits_closed_transaction_and_seals_bytes() {
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .expect("committed pinned BEAM fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_call")
            })
            .expect("real counter callback");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs)
                .expect("real BIF ABI"),
        };
        let prepared = PreparedTransactionTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("source and provider preparation");
        assert!(
            prepared
                .plan
                .sites()
                .iter()
                .enumerate()
                .any(|(ordinal, _)| prepared.costs.arithmetic(ordinal as u32).is_some())
        );
        let mut object = baseline_object_module(prepared.key()).expect("baseline object");
        let thunk = emit_transaction_operation_thunk(&mut object, "transaction_test_thunk")
            .expect("closed operation thunk");
        let mut draft =
            lower_transaction_frontiers(&mut object, &prepared.plan, &prepared.costs, thunk)
                .expect("source-bound transaction body");
        draft
            .verify_calls(&prepared.plan, &prepared.costs)
            .expect("original body proof");
        draft.test_corrupt_first_scalar_result_store();
        assert!(
            draft.verify_calls(&prepared.plan, &prepared.costs).is_err(),
            "a changed scalar destination must fail closed"
        );
        let emitted = prepared
            .emit(1024 * 1024)
            .expect("closed inspected transaction object");
        assert_eq!(emitted.artifact.manifest().definitions().len(), 3);
        emitted
            .artifact
            .manifest()
            .validate_object(emitted.artifact.object())
            .expect("actual object and manifest agree");
        assert!(emitted.proof.matches(&emitted.artifact));
        let mut tampered = emitted.artifact;
        tampered.object[0] ^= 1;
        assert!(!emitted.proof.matches(&tampered));
    }
}
