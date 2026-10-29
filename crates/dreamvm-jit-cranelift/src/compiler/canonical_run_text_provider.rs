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
    verification_plan: TransactionPlan,
    verification_sources: Box<[CanonicalRunSource]>,
    verification_bytes: u64,
    entry: NativeFunctionIdentity,
}

impl PreparedCanonicalRunTextArtifactBuild {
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
    ) -> Result<Self, CanonicalRunTextProviderError> {
        use CanonicalRunTextProviderError as Error;
        let plan = prepare_transaction_plan(module, head).map_err(|_| Error::Source)?;
        // Bound both independently reconstructed snapshots before reserving
        // their source and successor inventories.
        let site_count = plan.sites().len();
        let edge_count = plan.execution().actions().count();
        let source_bytes = site_count
            .checked_mul(core::mem::size_of::<CanonicalRunSource>())
            .and_then(|bytes| {
                bytes.checked_add(
                    edge_count
                        .checked_mul(2)?
                        .checked_add(site_count.checked_mul(4)?)?
                        .checked_mul(core::mem::size_of::<(u32, u32)>())?,
                )
            })
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(Error::Source)?;
        let prospective = plan
            .retained_heap_bytes()
            .and_then(|bytes| bytes.checked_add(source_bytes))
            .and_then(|bytes| bytes.checked_mul(2))
            .ok_or(Error::Source)?;
        if prospective > max_metadata_bytes {
            return Err(Error::Source);
        }
        let sources = canonical_run_sources(module, &plan, bif_table)
            .map_err(|_| Error::Source)?
            .into_boxed_slice();
        // Reconstruct from the bound source a second time for the independent
        // completed-function consumer; do not carry producer receipts as proof.
        let verification_plan =
            prepare_transaction_plan(module, head).map_err(|_| Error::Source)?;
        let verification_sources = canonical_run_sources(module, &verification_plan, bif_table)
            .map_err(|_| Error::Source)?
            .into_boxed_slice();
        let source_bytes = |sources: &[CanonicalRunSource]| -> Option<u64> {
            let base = sources
                .len()
                .checked_mul(core::mem::size_of::<CanonicalRunSource>())?;
            let bytes = sources.iter().try_fold(base, |total, source| {
                total.checked_add(
                    source
                        .select_targets
                        .capacity()
                        .checked_mul(core::mem::size_of::<(u32, u32)>())?,
                )
            })?;
            u64::try_from(bytes).ok()
        };
        let verification_bytes = verification_plan
            .retained_heap_bytes()
            .and_then(|size| size.checked_add(source_bytes(&verification_sources)?))
            .ok_or(Error::Source)?;
        let retained = plan
            .retained_heap_bytes()
            .and_then(|size| size.checked_add(source_bytes(&sources)?))
            .and_then(|size| size.checked_add(verification_bytes))
            .ok_or(Error::Source)?;
        if retained > max_metadata_bytes {
            return Err(Error::Source);
        }
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product = NativeExecutionProduct::CanonicalRunAbi36;
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 6, 1, 1, 2, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_canonical_run(
            module.metadata.source_identity,
            dimensions,
            source_fingerprint(&plan, &sources),
            canonical_run_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;
        let entry =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::CanonicalRunEntry);
        let mut definitions = BTreeMap::new();
        definitions.insert(
            entry,
            ArtifactConsumerDefinition {
                identity: entry,
                symbol: ArtifactFunctionSymbol::new(key.digest(), entry).linker_name(),
                linkage: ArtifactConsumerLinkage::CatalogEntry,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: Vec::new(),
                recipe: ArtifactEmissionRecipe::CanonicalRunEntry {
                    entry_label: head.entry.0,
                },
            },
        );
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
            sources,
            verification_plan,
            verification_sources,
            verification_bytes,
            entry,
        })
    }
}

/// Verified text and the immutable source facts used to bind it.
pub(crate) struct EmittedCanonicalRunTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) proof: CanonicalRunObjectProof,
    pub(crate) plan: TransactionPlan,
    pub(crate) sources: Box<[CanonicalRunSource]>,
    /// Verifier snapshot held alongside the producer packet during emission.
    pub(crate) verification_bytes: u64,
}

/// The actual inspected object is tied to its verified CLIF and persistent key.
pub(crate) struct CanonicalRunObjectProof {
    key: dreamvm_native_code::ArtifactKeyDigest,
    object: dreamvm_native_code::Fingerprint,
}

impl CanonicalRunObjectProof {
    pub(crate) fn matches(&self, artifact: &StaticModuleArtifact) -> bool {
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

impl PreparedCanonicalRunTextArtifactBuild {
    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedCanonicalRunTextArtifact, CanonicalRunTextProviderError> {
        use CanonicalRunTextProviderError as Error;
        let Self {
            prepared,
            key,
            plan,
            sources,
            verification_plan,
            verification_sources,
            verification_bytes,
            entry,
        } = self;
        let expected = (
            source_fingerprint(&plan, &sources),
            canonical_run_provider_layout_fingerprint(),
        );
        if key.canonical_run_fingerprints().map_err(|_| Error::Key)? != expected {
            return Err(Error::Key);
        }
        let consumer = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Key)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact)?;
        let arena =
            ArtifactModuleBindingArena::declare(&mut object, &consumer).map_err(|_| Error::Key)?;
        let mut draft = lower_canonical_run(&mut object, &sources);
        let proof = verify_completed_canonical_run(
            &draft.context.func,
            &verification_plan,
            &verification_sources,
            expected.0,
        )
        .ok_or(Error::Verification)?;
        if !proof.matches(&draft.context.func, expected.0) {
            return Err(Error::Verification);
        }
        arena
            .validate_completed_clif(entry, &draft.context.func)
            .map_err(|_| Error::Verification)?;
        let id = arena.definitions.get(&entry).ok_or(Error::Key)?.func_id;
        object
            .define_function(id, &mut draft.context)
            .map_err(|_| Error::Artifact)?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact)?;
        let inspected = inspect_artifact_module_object(&bytes, &consumer, &BTreeMap::new())
            .map_err(|_| Error::Artifact)?;
        let manifest = artifact_manifest_from_inspection(&key, &bytes, &consumer, &inspected)
            .map_err(|_| Error::Artifact)?;
        let proof = CanonicalRunObjectProof {
            key: key.digest(),
            object: dreamvm_native_code::Fingerprint::new(Sha256::digest(&bytes).into()),
        };
        Ok(EmittedCanonicalRunTextArtifact {
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            proof,
            plan,
            sources,
            verification_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninitialized_original_operand_refuses_native_source() {
        use crate::execution_word_lowering::canonical_run_control::{
            CanonicalRunOperation, canonical_run_sources,
        };
        use dreamvm_ir::{Instruction, Operand, Register};
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .expect("committed pinned BEAM fixture");
        let mut module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_call")
            })
            .expect("counter callback")
            .clone();
        let ip = module
            .label_offsets
            .get(&head.entry)
            .copied()
            .expect("entry")
            + 1;
        module.instructions[ip] = Instruction::Move {
            src: Operand::Register(Register::X(127)),
            dst: Register::X(0),
        };
        let plan =
            prepare_transaction_plan(&module, &head).expect("constructed unit invariant analyzes");
        let sources =
            canonical_run_sources(&module, &plan, &bifs).expect("bounded source preparation");
        let source = sources
            .iter()
            .find(|source| source.ip as usize == ip)
            .expect("mutated source");
        assert_eq!(
            source.operation,
            CanonicalRunOperation::BeforeSource,
            "the uninitialized input cannot become an admitted native leaf"
        );
    }

    #[test]
    fn real_gen_server_child_transfer_rejects_reversed_return_guard() {
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/gen_server"))
                .expect("committed pinned OTP gen_server");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_msg")
            })
            .expect("real gen_server request function");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("bound gen_server source");
        let expected = source_fingerprint(&prepared.plan, &prepared.sources);
        let mut object = baseline_object_module(prepared.key()).expect("baseline object");
        let mut draft = lower_canonical_run(&mut object, &prepared.sources);
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_some()
        );
        let target_offset = (core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            target
        ) + core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalTargetView,
            entry
        )) as i32;
        let child = draft.context.func.layout.blocks().flat_map(|block| draft.context.func.layout.block_insts(block))
            .find(|&inst| {
                let function = &draft.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == target_offset)
            }).expect("real gen_server emits an indirect child call");
        let code = draft.context.func.dfg.inst_args(child)[2];
        let ValueDef::Result(code_load, _) = draft.context.func.dfg.value_def(code) else {
            panic!("child code must be loaded")
        };
        let InstructionData::Load { offset, .. } = &mut draft.context.func.dfg.insts[code_load]
        else {
            panic!("child code load")
        };
        let original_offset = *offset;
        *offset = target_offset.into();
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "entry and code must come from the exact paired view"
        );
        let InstructionData::Load { offset, .. } = &mut draft.context.func.dfg.insts[code_load]
        else {
            unreachable!()
        };
        *offset = original_offset;
        let block = draft
            .context
            .func
            .layout
            .inst_block(child)
            .expect("child call block");
        let branch = draft
            .context
            .func
            .layout
            .last_inst(block)
            .expect("child return branch");
        let InstructionData::Brif { blocks, .. } = &mut draft.context.func.dfg.insts[branch] else {
            panic!("child call must branch on return")
        };
        blocks.swap(0, 1);
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none()
        );
        // TailReady may reload the paired target, but no other child outcome
        // may loop through that call or repeat the parent's preparation.
        let mut bad_tail = lower_canonical_run(&mut object, &prepared.sources);
        let child = bad_tail.context.func.layout.blocks().flat_map(|block| bad_tail.context.func.layout.block_insts(block))
            .find(|&inst| {
                let function = &bad_tail.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == target_offset)
            }).expect("real child trampoline");
        let child_block = bad_tail
            .context
            .func
            .layout
            .inst_block(child)
            .expect("child call block");
        let child_branch = bad_tail
            .context
            .func
            .layout
            .last_inst(child_block)
            .expect("child outcome branch");
        let InstructionData::Brif { blocks, .. } = &bad_tail.context.func.dfg.insts[child_branch]
        else {
            panic!("child outcome")
        };
        let tail_check = blocks[1].block(&bad_tail.context.func.dfg.value_lists);
        let tail_branch = bad_tail
            .context
            .func
            .layout
            .last_inst(tail_check)
            .expect("tail outcome branch");
        let InstructionData::Brif { blocks, .. } =
            &mut bad_tail.context.func.dfg.insts[tail_branch]
        else {
            panic!("tail outcome")
        };
        blocks.swap(0, 1);
        assert!(
            verify_completed_canonical_run(
                &bad_tail.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "only TailReady may reload the paired child target"
        );
        // A guard predicate must be read after the helper produces it.
        let mut stale = lower_canonical_run(&mut object, &prepared.sources);
        let tagged_offset = (core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            helpers
        ) + core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunHelpers,
            tagged_tuple
        )) as i32;
        let guard = stale.context.func.layout.blocks().flat_map(|block| stale.context.func.layout.block_insts(block))
            .find(|&inst| {
                let function = &stale.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == tagged_offset)
            }).expect("real tagged guard");
        let block = stale
            .context
            .func
            .layout
            .inst_block(guard)
            .expect("guard block");
        let branch = stale
            .context
            .func
            .layout
            .last_inst(block)
            .expect("guard result branch");
        let InstructionData::Brif { blocks, .. } = &stale.context.func.dfg.insts[branch] else {
            panic!("guard result branch")
        };
        let success = blocks[0].block(&stale.context.func.dfg.value_lists);
        let predicate_offset = core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            predicate
        ) as i32;
        let predicate = stale.context.func.layout.block_insts(success).find(|&inst|
            matches!(stale.context.func.dfg.insts[inst], InstructionData::Load { offset, .. } if i32::from(offset) == predicate_offset))
            .expect("tagged predicate load");
        stale.context.func.layout.remove_inst(predicate);
        stale.context.func.layout.insert_inst(predicate, guard);
        assert!(
            verify_completed_canonical_run(
                &stale.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "predicate cannot precede its helper"
        );
        let emitted = prepared
            .emit(4 * 1024 * 1024)
            .expect("inspected linked-call object");
        assert!(emitted.proof.matches(&emitted.artifact));
    }

    #[test]
    fn real_callback_admits_second_list_operands() {
        use crate::execution_word_lowering::canonical_run_control::{
            CanonicalRunOperation, canonical_run_sources,
        };
        use dreamvm_ir::{Instruction, Operand, Register};
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "native_canonical_run",
        ))
        .expect("committed linked fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_call")
            })
            .expect("real callback");
        let plan = prepare_transaction_plan(&module, head).expect("callback source plan");
        let sources =
            canonical_run_sources(&module, &plan, &bifs).expect("callback source binding");
        let (ip, _) = module
            .instructions
            .iter()
            .enumerate()
            .find(|(_, instruction)| {
                matches!(
                    instruction,
                    Instruction::PutList {
                        head: Operand::Register(Register::X(3)),
                        tail: Operand::Register(Register::X(1)),
                        dst: Register::X(1)
                    }
                )
            })
            .expect("second list construction");
        let source = sources
            .iter()
            .find(|source| source.ip as usize == ip)
            .expect("construction source");
        let site = &plan.sites()[source.ordinal as usize];
        assert!(
            matches!(source.operation, CanonicalRunOperation::PutList { .. }),
            "source declined: {source:?}, initialized: {:?}",
            site.initialized
        );
    }

    #[test]
    fn real_child_emits_cross_function_tail_transfer() {
        use crate::execution_word_lowering::canonical_run_control::CanonicalRunOperation;
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "native_canonical_run",
        ))
        .expect("committed pinned real child fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 1
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "child")
            })
            .expect("real linked child");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("bound child source");
        assert!(
            prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::CrossTail { .. })),
            "the real child must use the cross-function tail transfer"
        );
        assert!(
            prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::IsInteger { .. }))
        );
        assert!(
            prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::IsGe { .. }))
        );
        assert!(
            prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::MoveLiteral { .. }))
        );
        assert!(prepared.sources.iter().any(|site| matches!(site.operation, CanonicalRunOperation::PutList { kinds, .. } if kinds != 0)));
        let mut child_object =
            baseline_object_module(prepared.key()).expect("baseline child object");
        let child_draft = lower_canonical_run(&mut child_object, &prepared.sources);
        let helper_offsets: BTreeSet<i32> = child_draft
            .context
            .func
            .layout
            .blocks()
            .flat_map(|block| child_draft.context.func.layout.block_insts(block))
            .filter_map(|inst| {
                use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
                let function = &child_draft.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect {
                    return None;
                }
                let &callee = function.dfg.inst_args(inst).first()?;
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else {
                    return None;
                };
                let InstructionData::Load { offset, .. } = function.dfg.insts[load] else {
                    return None;
                };
                Some(i32::from(offset))
            })
            .collect();
        use crate::execution_word_lowering::canonical_run_entry_adapter::{
            CanonicalRunHelpers, CanonicalRunPrefix,
        };
        let base = core::mem::offset_of!(CanonicalRunPrefix, helpers);
        for offset in [
            core::mem::offset_of!(CanonicalRunHelpers, is_integer),
            core::mem::offset_of!(CanonicalRunHelpers, is_ge),
            core::mem::offset_of!(CanonicalRunHelpers, move_literal),
            core::mem::offset_of!(CanonicalRunHelpers, put_list),
            core::mem::offset_of!(CanonicalRunHelpers, local_tail_prepare),
        ] {
            assert!(
                helper_offsets.contains(&((base + offset) as i32)),
                "missing child helper at {offset}"
            );
        }
        // The failing function-clause edge is outside this function's source
        // directory. Once the guard executes it must hand off, not replay.
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let mut failed_guard = lower_canonical_run(&mut child_object, &prepared.sources);
        let integer_offset = (base + core::mem::offset_of!(CanonicalRunHelpers, is_integer)) as i32;
        let guard = failed_guard.context.func.layout.blocks().flat_map(|block| failed_guard.context.func.layout.block_insts(block))
            .find(|&inst| {
                let function = &failed_guard.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == integer_offset)
            }).expect("real integer guard");
        let source_block = failed_guard
            .context
            .func
            .layout
            .inst_block(guard)
            .expect("guard source block");
        let branch = failed_guard
            .context
            .func
            .layout
            .last_inst(source_block)
            .expect("guard outcome branch");
        let InstructionData::Brif { blocks, .. } = &failed_guard.context.func.dfg.insts[branch]
        else {
            panic!("guard outcome")
        };
        let success = blocks[0].block(&failed_guard.context.func.dfg.value_lists);
        let branch = failed_guard
            .context
            .func
            .layout
            .last_inst(success)
            .expect("predicate branch");
        let InstructionData::Brif { blocks, .. } = &failed_guard.context.func.dfg.insts[branch]
        else {
            panic!("predicate branch")
        };
        let failure = blocks[1].block(&failed_guard.context.func.dfg.value_lists);
        let ret = failed_guard
            .context
            .func
            .layout
            .last_inst(failure)
            .expect("committed failure return");
        let status = failed_guard.context.func.dfg.inst_args(ret)[0];
        let ValueDef::Result(status_inst, _) = failed_guard.context.func.dfg.value_def(status)
        else {
            panic!("constant status")
        };
        let InstructionData::UnaryImm { imm, .. } =
            &mut failed_guard.context.func.dfg.insts[status_inst]
        else {
            panic!("constant status")
        };
        *imm = (dreamvm_native_code::CanonicalRunOutcome::BeforeSource as i64).into();
        let expected = source_fingerprint(&prepared.plan, &prepared.sources);
        assert!(
            verify_completed_canonical_run(
                &failed_guard.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "a committed guard failure cannot resume before its source"
        );
        let loop_head = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "child_loop")
            })
            .expect("real linked child loop");
        let loop_runtime = prepared.key().dimensions().runtime.clone();
        let loop_prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            loop_head,
            &bifs,
            loop_runtime,
            u64::MAX,
        )
        .expect("bound child loop source");
        assert!(
            loop_prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::IsNil { .. }))
        );
        assert!(
            loop_prepared
                .sources
                .iter()
                .any(|site| matches!(site.operation, CanonicalRunOperation::LocalTail { .. }))
        );
        let emitted_loop = loop_prepared
            .emit(4 * 1024 * 1024)
            .expect("audited child loop object");
        assert!(emitted_loop.proof.matches(&emitted_loop.artifact));
        let emitted = prepared
            .emit(4 * 1024 * 1024)
            .expect("audited child object");
        assert!(emitted.proof.matches(&emitted.artifact));
    }

    #[test]
    fn real_ring_loop_emits_mailbox_and_self_tail_control() {
        use crate::execution_word_lowering::canonical_run_entry_adapter::{
            CanonicalRunHelpers, CanonicalRunPrefix,
        };
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("ring"))
            .expect("committed pinned ring fixture");
        let module = dreamvm_ir::lower(&beam, &bifs).expect("real source lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "loop")
            })
            .expect("original ring token loop");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("bound ring source");
        let expected = source_fingerprint(&prepared.plan, &prepared.sources);
        let mut object = baseline_object_module(prepared.key()).expect("baseline object");
        let mut draft = lower_canonical_run(&mut object, &prepared.sources);
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_some()
        );
        let helper_calls: BTreeSet<i32> = draft
            .context
            .func
            .layout
            .blocks()
            .flat_map(|block| draft.context.func.layout.block_insts(block))
            .filter_map(|inst| {
                let function = &draft.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect {
                    return None;
                }
                let &callee = function.dfg.inst_args(inst).first()?;
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else {
                    return None;
                };
                let InstructionData::Load { offset, .. } = function.dfg.insts[load] else {
                    return None;
                };
                Some(i32::from(offset))
            })
            .collect();
        let base = core::mem::offset_of!(CanonicalRunPrefix, helpers);
        for offset in [
            core::mem::offset_of!(CanonicalRunHelpers, loop_rec),
            core::mem::offset_of!(CanonicalRunHelpers, loop_rec_end),
            core::mem::offset_of!(CanonicalRunHelpers, remove_message),
            core::mem::offset_of!(CanonicalRunHelpers, wait),
            core::mem::offset_of!(CanonicalRunHelpers, send),
            core::mem::offset_of!(CanonicalRunHelpers, local_tail_prepare),
        ] {
            assert!(
                helper_calls.contains(&((base + offset) as i32)),
                "missing ring helper at {offset}"
            );
        }
        let tail_offset =
            (base + core::mem::offset_of!(CanonicalRunHelpers, local_tail_prepare)) as i32;
        let tail = draft.context.func.layout.blocks().flat_map(|block| draft.context.func.layout.block_insts(block))
            .find(|&inst| {
                let function = &draft.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == tail_offset)
            }).expect("self-tail prepare call");
        let source_block = draft
            .context
            .func
            .layout
            .inst_block(tail)
            .expect("tail source block");
        let ready = draft
            .context
            .func
            .layout
            .last_inst(source_block)
            .expect("tail ready guard");
        let InstructionData::Brif { blocks, .. } = &draft.context.func.dfg.insts[ready] else {
            panic!("tail ready branch")
        };
        let target_check = blocks[0].block(&draft.context.func.dfg.value_lists);
        let guard = draft
            .context
            .func
            .layout
            .last_inst(target_check)
            .expect("tail target guard");
        let InstructionData::Brif { blocks, .. } = &mut draft.context.func.dfg.insts[guard] else {
            panic!("tail target branch")
        };
        blocks.swap(0, 1);
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "self-tail must check exact target before looping"
        );
        let emitted = prepared
            .emit(4 * 1024 * 1024)
            .expect("inspected ring object");
        assert!(emitted.proof.matches(&emitted.artifact));
    }

    #[test]
    fn real_counter_producer_rejects_changed_source_receipt() {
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
        let mut other_runtime = runtime.clone();
        other_runtime.runtime_profile = "other".to_owned();
        let prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            runtime,
            u64::MAX,
        )
        .expect("bound source and provider");
        let expected = source_fingerprint(&prepared.plan, &prepared.sources);
        let mut object = baseline_object_module(prepared.key()).expect("baseline object");
        let mut draft = lower_canonical_run(&mut object, &prepared.sources);
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_some()
        );
        let receipt_offset = core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            source_ip
        ) as i32;
        let receipt = draft.context.func.layout.blocks().flat_map(|block| draft.context.func.layout.block_insts(block))
            .find(|&inst| matches!(draft.context.func.dfg.insts[inst], cranelift_codegen::ir::InstructionData::Store { offset, .. } if i32::from(offset) == receipt_offset))
            .expect("emitted source receipt");
        let cranelift_codegen::ir::InstructionData::Store { offset, .. } =
            &mut draft.context.func.dfg.insts[receipt]
        else {
            unreachable!()
        };
        *offset = (receipt_offset + 4).into();
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none()
        );
        let cranelift_codegen::ir::InstructionData::Store { offset, .. } =
            &mut draft.context.func.dfg.insts[receipt]
        else {
            unreachable!()
        };
        *offset = receipt_offset.into();
        let result_offset = core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            scalar_result
        ) as i32;
        let result_store = draft.context.func.layout.blocks().flat_map(|block| draft.context.func.layout.block_insts(block))
            .find(|&inst| matches!(draft.context.func.dfg.insts[inst], cranelift_codegen::ir::InstructionData::Store { offset, .. } if i32::from(offset) == result_offset))
            .expect("real callback emits Small arithmetic");
        let cranelift_codegen::ir::InstructionData::Store { offset, .. } =
            &mut draft.context.func.dfg.insts[result_store]
        else {
            unreachable!()
        };
        *offset = (result_offset + 8).into();
        assert!(
            verify_completed_canonical_run(
                &draft.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none()
        );
        // A valid exchange address is insufficient if loaded before prepare.
        let mut stale = lower_canonical_run(&mut object, &prepared.sources);
        let helper_offset = (core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            helpers
        ) + core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunHelpers,
            scalar_prepare
        )) as i32;
        let prepare = stale.context.func.layout.blocks().flat_map(|block| stale.context.func.layout.block_insts(block))
            .find(|&inst| {
                use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
                let function = &stale.context.func;
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == helper_offset)
            }).expect("real scalar prepare");
        let block = stale
            .context
            .func
            .layout
            .inst_block(prepare)
            .expect("prepare block");
        let branch = stale
            .context
            .func
            .layout
            .last_inst(block)
            .expect("prepare branch");
        let cranelift_codegen::ir::InstructionData::Brif { blocks, .. } =
            &stale.context.func.dfg.insts[branch]
        else {
            panic!("prepare guard")
        };
        let calculate = blocks[0].block(&stale.context.func.dfg.value_lists);
        let input_offset = core::mem::offset_of!(
            crate::execution_word_lowering::canonical_run_entry_adapter::CanonicalRunPrefix,
            scalar_inputs
        ) as i32;
        let input = stale.context.func.layout.block_insts(calculate).find(|&inst|
            matches!(stale.context.func.dfg.insts[inst], cranelift_codegen::ir::InstructionData::Load { offset, .. } if i32::from(offset) == input_offset))
            .expect("prepared scalar input");
        stale.context.func.layout.remove_inst(input);
        stale.context.func.layout.insert_inst(input, prepare);
        assert!(
            verify_completed_canonical_run(
                &stale.context.func,
                &prepared.verification_plan,
                &prepared.verification_sources,
                expected
            )
            .is_none(),
            "scalar input cannot precede preparation"
        );
        let emitted = prepared.emit(1024 * 1024).expect("inspected object");
        assert_eq!(emitted.artifact.manifest().definitions().len(), 1);
        emitted
            .artifact
            .manifest()
            .validate_object(emitted.artifact.object())
            .expect("object matches manifest");
        assert!(emitted.proof.matches(&emitted.artifact));
        let mut artifact = emitted.artifact;
        artifact.object[0] ^= 1;
        assert!(!emitted.proof.matches(&artifact));
        artifact.object[0] ^= 1;
        let accounting = crate::safe_artifact_loader::ArtifactAccountingScope::new();
        let first = crate::safe_artifact_loader::load_canonical_run_artifact_for_store(
            artifact,
            emitted.proof,
            &accounting,
        )
        .expect("verified canonical object loads");
        let extent = first
            .qualify_canonical_run_extent(&emitted.plan, &emitted.sources)
            .expect("exact packet qualifies");
        assert!(first.canonical_run_entry(&extent).is_some());
        let mut changed_sources = emitted.sources.to_vec();
        changed_sources[0].ip ^= 1;
        assert!(
            first
                .qualify_canonical_run_extent(&emitted.plan, &changed_sources)
                .is_none(),
            "altered source facts cannot qualify an entry"
        );
        let other = PreparedCanonicalRunTextArtifactBuild::prepare(
            &module,
            function,
            &bifs,
            other_runtime,
            u64::MAX,
        )
        .expect("other runtime preparation")
        .emit(1024 * 1024)
        .expect("other runtime object");
        let second = crate::safe_artifact_loader::load_canonical_run_artifact_for_store(
            other.artifact,
            other.proof,
            &accounting,
        )
        .expect("other verified object loads");
        assert!(
            second.canonical_run_entry(&extent).is_none(),
            "extent cannot authorize a different object"
        );
    }
    #[test]
    fn real_reply_guards_and_external_tail_reject_wrong_helpers() {
        use crate::execution_word_lowering::canonical_run_entry_adapter::{
            CanonicalRunHelpers, CanonicalRunPrefix,
        };
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        for (fixture, name, arity, required) in [
            (
                "otp/gen",
                "reply",
                2,
                vec![
                    core::mem::offset_of!(CanonicalRunHelpers, is_tuple),
                    core::mem::offset_of!(CanonicalRunHelpers, is_nonempty_list),
                    core::mem::offset_of!(CanonicalRunHelpers, test_arity),
                    core::mem::offset_of!(CanonicalRunHelpers, is_reference),
                ],
            ),
            (
                "g1_counter",
                "increment",
                1,
                vec![core::mem::offset_of!(
                    CanonicalRunHelpers,
                    external_tail_prepare
                )],
            ),
            (
                "otp/gen",
                "do_call",
                4,
                vec![core::mem::offset_of!(CanonicalRunHelpers, self_bif)],
            ),
            (
                "otp/gen_server",
                "handle_msg",
                3,
                vec![core::mem::offset_of!(
                    CanonicalRunHelpers,
                    select_tuple_arity
                )],
            ),
        ] {
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
                .expect("committed pinned fixture");
            let module = dreamvm_ir::lower(&beam, &bifs).expect("fixture lowers");
            let function = module
                .functions
                .iter()
                .find(|function| {
                    function.arity == arity
                        && module
                            .atom(function.name)
                            .is_some_and(|atom| atom.as_str() == name)
                })
                .expect("original function");
            let runtime = RuntimeIdentity {
                otp_release: "test".to_owned(),
                runtime_profile: "test".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
                bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
            };
            let prepared = PreparedCanonicalRunTextArtifactBuild::prepare(
                &module,
                function,
                &bifs,
                runtime,
                u64::MAX,
            )
            .expect("original source plan");
            let expected = source_fingerprint(&prepared.plan, &prepared.sources);
            let mut object = baseline_object_module(prepared.key()).expect("baseline object");
            for helper_offset in required {
                let mut draft = lower_canonical_run(&mut object, &prepared.sources);
                assert!(
                    verify_completed_canonical_run(
                        &draft.context.func,
                        &prepared.verification_plan,
                        &prepared.verification_sources,
                        expected
                    )
                    .is_some(),
                    "original {fixture}:{name}"
                );
                let absolute =
                    (core::mem::offset_of!(CanonicalRunPrefix, helpers) + helper_offset) as i32;
                let call = draft.context.func.layout.blocks().flat_map(|block| draft.context.func.layout.block_insts(block))
                    .find(|&inst| {
                        let function = &draft.context.func;
                        if function.dfg.insts[inst].opcode() != Opcode::CallIndirect { return false; }
                        let Some(&callee) = function.dfg.inst_args(inst).first() else { return false; };
                        let ValueDef::Result(load, _) = function.dfg.value_def(callee) else { return false; };
                        matches!(function.dfg.insts[load], InstructionData::Load { offset, .. } if i32::from(offset) == absolute)
                    }).unwrap_or_else(|| panic!("{fixture}:{name} missing required helper {helper_offset}"));
                if helper_offset == core::mem::offset_of!(CanonicalRunHelpers, is_reference) {
                    let block = draft
                        .context
                        .func
                        .layout
                        .inst_block(call)
                        .expect("guard block");
                    let branch = draft
                        .context
                        .func
                        .layout
                        .last_inst(block)
                        .expect("helper result branch");
                    let InstructionData::Brif { blocks, .. } =
                        &draft.context.func.dfg.insts[branch]
                    else {
                        panic!("helper result branch")
                    };
                    let success = blocks[0].block(&draft.context.func.dfg.value_lists);
                    let branch = draft
                        .context
                        .func
                        .layout
                        .last_inst(success)
                        .expect("guard predicate branch");
                    let InstructionData::Brif { blocks, .. } =
                        &mut draft.context.func.dfg.insts[branch]
                    else {
                        panic!("guard predicate branch")
                    };
                    blocks.swap(0, 1);
                    assert!(
                        verify_completed_canonical_run(
                            &draft.context.func,
                            &prepared.verification_plan,
                            &prepared.verification_sources,
                            expected
                        )
                        .is_none(),
                        "reversed reference guard must refuse"
                    );
                    let InstructionData::Brif { blocks, .. } =
                        &mut draft.context.func.dfg.insts[branch]
                    else {
                        unreachable!()
                    };
                    blocks.swap(0, 1);
                }
                if helper_offset
                    == core::mem::offset_of!(CanonicalRunHelpers, external_tail_prepare)
                {
                    let coordinate = draft.context.func.dfg.inst_args(call)[4];
                    let ValueDef::Result(constant, _) =
                        draft.context.func.dfg.value_def(coordinate)
                    else {
                        panic!("tail source coordinate")
                    };
                    let InstructionData::UnaryImm { imm, .. } =
                        &mut draft.context.func.dfg.insts[constant]
                    else {
                        panic!("tail source coordinate")
                    };
                    let original = *imm;
                    *imm = 123456789_i64.into();
                    assert!(
                        verify_completed_canonical_run(
                            &draft.context.func,
                            &prepared.verification_plan,
                            &prepared.verification_sources,
                            expected
                        )
                        .is_none(),
                        "changed external tail target must refuse"
                    );
                    let InstructionData::UnaryImm { imm, .. } =
                        &mut draft.context.func.dfg.insts[constant]
                    else {
                        unreachable!()
                    };
                    *imm = original;
                }
                let callee = draft.context.func.dfg.inst_args(call)[0];
                let ValueDef::Result(load, _) = draft.context.func.dfg.value_def(callee) else {
                    unreachable!()
                };
                let InstructionData::Load { offset, .. } = &mut draft.context.func.dfg.insts[load]
                else {
                    unreachable!()
                };
                *offset = (absolute + 8).into();
                assert!(
                    verify_completed_canonical_run(
                        &draft.context.func,
                        &prepared.verification_plan,
                        &prepared.verification_sources,
                        expected
                    )
                    .is_none(),
                    "changed {fixture}:{name} helper must refuse"
                );
            }
        }
    }
}
