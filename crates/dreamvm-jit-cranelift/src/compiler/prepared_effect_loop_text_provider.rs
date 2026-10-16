//! Closed object producer for one source-derived prepared BIF loop.
//!
//! The entry and body edges are local relocations. The only indirect call is
//! in the boundary thunk, where the original invocation supplies its private
//! audited callback. Source binding and the bounded instruction snapshot are
//! prepared on the request side; full CLIF Context lowering happens only in
//! the admitted worker. The source snapshot remains a bounded pre-submit
//! allocation, like the existing text providers' source preparation.

use super::*;
use crate::execution_word_lowering::prepared_effect_loop::{
    PreparedEffectLoopDraft, PreparedEffectLoopError, prepared_effect_loop_layout_fingerprint,
};
use crate::execution_word_lowering::prepared_effect_loop_body::{
    PreparedEffectLoopBodyError, lower_prepared_effect_loop_body,
    lower_prepared_effect_loop_boundary, lower_prepared_effect_loop_entry,
};
use cranelift_codegen::ir::UserFuncName;
use cranelift_codegen::ir::{InstructionData, Opcode};
use cranelift_module::Module;
use cranelift_object::ObjectModule;
use dreamvm_native_code::Fingerprint;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreparedEffectLoopTextProviderError {
    #[error("prepared-effect source plan rejected the function")]
    Source(#[from] PreparedEffectLoopError),
    #[error("prepared-effect scalar body rejected its sealed source plan")]
    Lowering(#[from] PreparedEffectLoopBodyError),
    #[error("prepared-effect persistent key or closure refused")]
    Key,
    #[error("prepared-effect provider commitment differs")]
    Commitment,
    #[error("prepared-effect source snapshot exceeds its admitted transient budget")]
    SourceSnapshotBudget,
    #[error("prepared-effect {stage} failed: {source}")]
    Artifact {
        stage: &'static str,
        #[source]
        source: Box<dyn std::error::Error>,
    },
    #[error("prepared-effect {stage} invariant failed: {reason}")]
    ArtifactInvariant {
        stage: &'static str,
        reason: &'static str,
    },
}

pub(crate) struct PreparedEffectLoopTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    draft: PreparedEffectLoopDraft,
    source: dreamvm_ir::BeamSourceIdentity,
    entry: NativeFunctionIdentity,
    body: NativeFunctionIdentity,
    callout: NativeFunctionIdentity,
}

pub(crate) struct EmittedPreparedEffectLoopArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) plan: dreamvm_native_statepoint::PreparedEffectLoopPlan,
    pub(crate) effect_bif: dreamvm_term::BifRef,
    pub(crate) transient_source_snapshot_bytes: u64,
}

impl PreparedEffectLoopTextArtifactBuild {
    pub(crate) fn transient_source_snapshot_bytes(&self) -> Option<u64> {
        self.draft.source_snapshot_bytes()
    }

    pub(crate) fn entry_shape(&self) -> (usize, u32) {
        let plan = self.draft.plan();
        (
            plan.sites()[plan.entry() as usize].source.offset.index(),
            plan.execution().function.arity,
        )
    }

    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, PreparedEffectLoopTextProviderError> {
        use PreparedEffectLoopTextProviderError as Error;

        let draft = PreparedEffectLoopDraft::prepare(module, head, bif_table)?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;

        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::PreparedBifEffectLoopAbi21;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 4, 1, 1, 2, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_prepared_bif_effect_loop(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*draft.plan().fingerprint()),
            prepared_effect_loop_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;

        let entry = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::PreparedBifEffectLoopEntry,
        );
        let body = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::PreparedBifEffectLoopBody,
        );
        let callout =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::PreparedBifEffectCallout);

        let definitions = [
            prepared_definition(
                &key,
                entry,
                ArtifactConsumerLinkage::CatalogEntry,
                Some(body),
                ArtifactEmissionRecipe::PreparedEffectLoopEntry {
                    entry_label: head.entry.0,
                    body,
                },
            ),
            prepared_definition(
                &key,
                body,
                ArtifactConsumerLinkage::InternalBody,
                Some(callout),
                ArtifactEmissionRecipe::PreparedEffectLoopBody {
                    entry_label: head.entry.0,
                    callout,
                },
            ),
            prepared_definition(
                &key,
                callout,
                ArtifactConsumerLinkage::InternalBody,
                None,
                ArtifactEmissionRecipe::PreparedEffectLoopCallout {
                    entry_label: head.entry.0,
                },
            ),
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
        .map_err(|_| Error::Key)?;

        Ok(Self {
            prepared,
            key,
            draft,
            source: module.metadata.source_identity,
            entry,
            body,
            callout,
        })
    }

    pub(crate) fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }

    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
        max_transient_build_bytes: u64,
    ) -> Result<EmittedPreparedEffectLoopArtifact, PreparedEffectLoopTextProviderError> {
        use PreparedEffectLoopTextProviderError as Error;

        let Self {
            prepared,
            key,
            draft,
            source,
            entry,
            body,
            callout,
        } = self;
        if key
            .prepared_bif_effect_loop_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*draft.plan().fingerprint()),
                prepared_effect_loop_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        if source != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
            return Err(Error::Commitment);
        }
        let transient_source_snapshot_bytes = draft
            .source_snapshot_bytes()
            .ok_or(Error::SourceSnapshotBudget)?;
        if transient_source_snapshot_bytes > max_transient_build_bytes {
            return Err(Error::SourceSnapshotBudget);
        }
        // Context construction is intentionally inside the admitted worker
        // build. Same-head requests can coalesce before any CLIF body is made.
        let body_draft = lower_prepared_effect_loop_body(&draft)?;

        let plan = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key)
            .map_err(|source| artifact_error("baseline object", source))?;
        let arena = ArtifactModuleBindingArena::declare(&mut object, &plan)
            .map_err(|source| artifact_error("declare graph", source))?;

        let entry_id = arena.definitions[&entry].func_id;
        let body_id = arena.definitions[&body].func_id;
        let callout_id = arena.definitions[&callout].func_id;
        let mut entry_draft = lower_prepared_effect_loop_entry();
        let mut body_draft = body_draft;
        let mut callout_draft = lower_prepared_effect_loop_boundary();

        replace_placeholder_with_local_call(
            &mut object,
            &mut entry_draft.context,
            entry_draft.body_call,
            body_id,
        )
        .map_err(|reason| Error::ArtifactInvariant {
            stage: "entry local edge",
            reason,
        })?;
        replace_placeholder_with_local_call(
            &mut object,
            &mut body_draft.context,
            body_draft.boundary_call,
            callout_id,
        )
        .map_err(|reason| Error::ArtifactInvariant {
            stage: "body local edge",
            reason,
        })?;

        for (identity, func_id, context, stage) in [
            (entry, entry_id, &mut entry_draft.context, "entry context"),
            (body, body_id, &mut body_draft.context, "body context"),
            (
                callout,
                callout_id,
                &mut callout_draft.context,
                "callout context",
            ),
        ] {
            context.func.name = UserFuncName::user(0, func_id.as_u32());
            if context.func.signature.call_conv != CallConv::SystemV {
                return Err(Error::Commitment);
            }
            arena
                .validate_completed_clif(identity, &context.func)
                .map_err(|source| artifact_error(stage, source))?;
        }

        object
            .define_function(entry_id, &mut entry_draft.context)
            .map_err(|source| artifact_error("define entry", source))?;
        object
            .define_function(body_id, &mut body_draft.context)
            .map_err(|source| artifact_error("define body", source))?;
        object
            .define_function(callout_id, &mut callout_draft.context)
            .map_err(|source| artifact_error("define callout", source))?;

        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer
            .finish(emission)
            .map_err(|source| artifact_error("emit object", source))?;
        let inspected = inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new())
            .map_err(|source| artifact_error("inspect object", source))?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &plan, &inspected)
            .map_err(|source| artifact_error("validate manifest", source))?;
        let (source_plan, effect_bif) = draft.into_parts();
        Ok(EmittedPreparedEffectLoopArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            plan: source_plan,
            effect_bif,
            transient_source_snapshot_bytes,
        })
    }
}

fn artifact_error(
    stage: &'static str,
    source: impl std::error::Error + 'static,
) -> PreparedEffectLoopTextProviderError {
    PreparedEffectLoopTextProviderError::Artifact {
        stage,
        source: Box::new(source),
    }
}

fn prepared_definition(
    key: &PersistentArtifactKey,
    identity: NativeFunctionIdentity,
    linkage: ArtifactConsumerLinkage,
    target: Option<NativeFunctionIdentity>,
    recipe: ArtifactEmissionRecipe,
) -> ArtifactConsumerDefinition {
    ArtifactConsumerDefinition {
        identity,
        symbol: ArtifactFunctionSymbol::new(key.digest(), identity).linker_name(),
        linkage,
        calling_convention: ArtifactCallConvention::Standard,
        local_bindings: target
            .map(|target| vec![ArtifactLocalBinding { ordinal: 0, target }])
            .unwrap_or_default(),
        recipe,
    }
}

fn replace_placeholder_with_local_call(
    object: &mut ObjectModule,
    context: &mut Context,
    instruction: cranelift_codegen::ir::Inst,
    target: cranelift_module::FuncId,
) -> Result<(), &'static str> {
    let InstructionData::CallIndirect { mut args, .. } = context.func.dfg.insts[instruction] else {
        return Err("placeholder is not an indirect call");
    };
    // CallIndirect stores its callee as args[0]. A direct Call stores only
    // the function's ABI arguments, so remove that value when binding this
    // placeholder to the graph's local definition.
    if args.len(&context.func.dfg.value_lists) == 0 {
        return Err("indirect call placeholder has no callee operand");
    }
    args.remove(0, &mut context.func.dfg.value_lists);
    let func_ref = object.declare_func_in_func(target, &mut context.func);
    context.func.dfg.insts[instruction] = InstructionData::Call {
        opcode: Opcode::Call,
        func_ref,
        args,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_native_code::Fingerprint;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn real_counter_provider_emits_the_closed_three_definition_graph() {
        let bifs = BifTable::new();
        let representation =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
                .expect("committed pinned counter fixture parses");
        let module = dreamvm_ir::lower(&representation, &bifs)
            .expect("counter fixture lowers through the real loader");
        let head = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "add_loop")
            })
            .expect("counter loop function exists");
        let runtime = RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "prepared-effect-provider-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([0; 32]),
            bif_abi: Fingerprint::new([0; 32]),
        };
        let artifact = PreparedEffectLoopTextArtifactBuild::prepare(&module, head, &bifs, runtime)
            .expect("real source plan prepares")
            .emit(1 << 20, 64 << 20)
            .expect("closed object and manifest emit");

        let definitions = artifact.artifact.manifest.definitions();
        assert_eq!(definitions.len(), 3);
        assert_eq!(artifact.artifact.manifest.relocations().len(), 2);
        let entry = definitions
            .iter()
            .find(|definition| {
                definition.identity().role() == NativeFunctionRole::PreparedBifEffectLoopEntry
            })
            .expect("one catalog entry");
        let body = definitions
            .iter()
            .find(|definition| {
                definition.identity().role() == NativeFunctionRole::PreparedBifEffectLoopBody
            })
            .expect("one internal body");
        let callout = definitions
            .iter()
            .find(|definition| {
                definition.identity().role() == NativeFunctionRole::PreparedBifEffectCallout
            })
            .expect("one local callout thunk");
        assert_eq!(entry.local_contexts(), &[body.identity()]);
        assert_eq!(body.local_contexts(), &[callout.identity()]);
        assert!(callout.local_contexts().is_empty());
        assert_eq!(
            artifact.artifact.manifest.relocations()[0].source(),
            entry.identity()
        );
        assert_eq!(
            artifact.artifact.manifest.relocations()[0].target(),
            body.identity()
        );
        assert_eq!(
            artifact.artifact.manifest.relocations()[1].source(),
            body.identity()
        );
        assert_eq!(
            artifact.artifact.manifest.relocations()[1].target(),
            callout.identity()
        );
        assert_eq!(
            artifact.artifact.manifest.key().dimensions().product,
            NativeExecutionProduct::PreparedBifEffectLoopAbi21
        );
        assert_eq!(
            artifact.plan.call_target().module(),
            "counters",
            "the retained packet remains source-derived"
        );
    }
}
