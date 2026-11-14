//! Concrete selected integer object producer; no runtime invocation authority.
use super::*;
use crate::execution_word_lowering::entry_adapter::{
    emit_integer_entry_adapter, integer_provider_layout_fingerprint,
};
use dreamvm_native_code::Fingerprint;
use dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints;

#[derive(Debug, thiserror::Error)]
pub(crate) enum IntegerTextProviderError {
    #[error("integer body has no supported scalar shape")]
    Unsupported,
    #[error("integer body admission refused the source region")]
    Lowering,
    #[error("actual integer statepoint sealing refused")]
    Statepoints,
    #[error("selected integer persistent key refused")]
    Key,
    #[error("selected prepared build closure refused")]
    Prepared,
    #[error("selected integer object backend refused during {stage}")]
    Artifact { stage: &'static str },
    #[error("selected integer entry adapter refused")]
    Adapter,
    #[error("selected integer commitments differ from actual producer inputs")]
    Commitment,
    #[error("selected integer control storage could not be reserved")]
    Allocation,
}

pub(crate) struct PreparedIntegerTextArtifactBuild {
    prepared: PreparedTextArtifactBuild,
    key: PersistentArtifactKey,
    body: Context,
    statepoints: OwnedIntegerRecursionStatepoints,
    entry_identity: NativeFunctionIdentity,
    body_identity: NativeFunctionIdentity,
    body_proof: super::integer_machine_child_proof::VerifiedIntegerMachineChildClif,
    scalar_binary_sites: Vec<dreamvm_interp::NativeScalarBinarySite>,
}
pub(crate) struct EmittedIntegerTextArtifact {
    pub(crate) artifact: StaticModuleArtifact,
    pub(crate) statepoints: OwnedIntegerRecursionStatepoints,
    pub(crate) scalar_binary_sites: Vec<dreamvm_interp::NativeScalarBinarySite>,
    pub(crate) machine_child_proof:
        super::integer_machine_child_proof::IntegerMachineChildObjectProof,
}
impl PreparedIntegerTextArtifactBuild {
    pub(crate) fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }
    pub(crate) fn statepoints(&self) -> &OwnedIntegerRecursionStatepoints {
        &self.statepoints
    }
    pub(crate) fn prepare(
        module: &DreamModule,
        head: &FunctionIr,
        bif_table: &BifTable,
        mut runtime: RuntimeIdentity,
    ) -> Result<Self, IntegerTextProviderError> {
        use crate::execution_word_lowering::RecursiveCallPublicationError as Lowering;
        use IntegerTextProviderError as Error;
        #[allow(unused_mut)]
        let mut draft =
            lower_execution_word_integer_body(module, head, bif_table, CallConv::SystemV).map_err(
                |error| match error {
                    // These are immutable closed-product admission restrictions,
                    // not construction failures that a resource retry can repair.
                    Lowering::NotRecursion
                    | Lowering::UnsupportedIntegerBody
                    | Lowering::UnsupportedInitialization
                    | Lowering::UninitializedWord
                    | Lowering::ProofLimit
                    | Lowering::TailFrame => Error::Unsupported,
                    Lowering::Storage => Error::Allocation,
                    Lowering::NotLocalCall
                    | Lowering::NonmemberCall
                    | Lowering::RegisterExtent
                    | Lowering::Offset
                    | Lowering::Semantic => Error::Lowering,
                },
            )?;
        let body_identity =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ExecutionWordIntegerBody);
        let body_proof = super::integer_machine_child_proof::verify_body_with_module(
            &draft,
            body_identity,
            module,
        )
        .ok_or(Error::Statepoints)?;
        let scalar_binary_sites = draft
            .take_scalar_binary_sites()
            .map_err(|_| Error::Allocation)?;
        let (body, statepoints) = draft
            .into_context_and_statepoints()
            .map_err(|error| match error {
                dreamvm_native_statepoint::IntegerRecursionBeforeInstructionRejection::Allocation => Error::Allocation,
                _ => Error::Statepoints,
            })?;
        runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
        runtime.bif_abi =
            crate::static_catalog::static_bif_abi_fingerprint(bif_table).map_err(|_| Error::Key)?;
        let mut dimensions = current_static_artifact_dimensions(runtime);
        dimensions.product =
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT;
        // Lowering schema 8 binds the direct private child-body call and its
        // independently verified canonical argument and parent-flow contract.
        dimensions.schemas =
            ArtifactSchemaVersions::new(ARTIFACT_MANIFEST_ENCODING_VERSION, 8, 1, 1, 5, 2, 2, 2);
        let key = PersistentArtifactKey::try_new_execution_word_integer(
            module.metadata.source_identity,
            dimensions,
            Fingerprint::new(*statepoints.fingerprint()),
            integer_provider_layout_fingerprint(),
        )
        .map_err(|_| Error::Key)?;
        let entry_identity = NativeFunctionIdentity::new(
            head.entry.0,
            NativeFunctionRole::ExecutionWordIntegerEntry,
        );
        let body_identity =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ExecutionWordIntegerBody);
        let mut members = Vec::new();
        members
            .try_reserve_exact(statepoints.execution().len())
            .map_err(|_| Error::Allocation)?;
        members.extend(statepoints.execution().iter().map(|ir| ir.source.entry.0));
        let definitions = [
            ArtifactConsumerDefinition {
                identity: entry_identity,
                symbol: ArtifactFunctionSymbol::new(key.digest(), entry_identity).linker_name(),
                linkage: ArtifactConsumerLinkage::CatalogEntry,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: vec![ArtifactLocalBinding {
                    ordinal: 0,
                    target: body_identity,
                }],
                recipe: ArtifactEmissionRecipe::IntegerEntryWrapper {
                    entry_label: head.entry.0,
                    body: body_identity,
                },
            },
            ArtifactConsumerDefinition {
                identity: body_identity,
                symbol: ArtifactFunctionSymbol::new(key.digest(), body_identity).linker_name(),
                linkage: ArtifactConsumerLinkage::InternalBody,
                calling_convention: ArtifactCallConvention::Standard,
                local_bindings: Vec::new(),
                recipe: ArtifactEmissionRecipe::IntegerBody {
                    members,
                    selected_entry: head.entry.0,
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
        let consumer = ArtifactConsumerPlan {
            artifact_key: ArtifactPlanKey::Persistent(Box::new(key.clone())),
            definitions,
            rejected_entries,
        };
        let prepared = PreparedTextArtifactBuild::try_new(consumer).map_err(|_| Error::Prepared)?;
        Ok(Self {
            prepared,
            key,
            body,
            statepoints,
            entry_identity,
            body_identity,
            body_proof,
            scalar_binary_sites,
        })
    }
    pub(crate) fn emit(
        self,
        max_object_bytes: usize,
    ) -> Result<EmittedIntegerTextArtifact, IntegerTextProviderError> {
        use IntegerTextProviderError as Error;
        let Self {
            prepared,
            key,
            mut body,
            statepoints,
            entry_identity,
            body_identity,
            body_proof,
            scalar_binary_sites,
        } = self;
        if key
            .execution_word_integer_fingerprints()
            .map_err(|_| Error::Key)?
            != (
                Fingerprint::new(*statepoints.fingerprint()),
                integer_provider_layout_fingerprint(),
            )
        {
            return Err(Error::Commitment);
        }
        let plan = prepared
            .into_consumer_for_key(&key)
            .map_err(|_| Error::Prepared)?;
        let mut object = baseline_object_module(&key).map_err(|_| Error::Artifact {
            stage: "backend initialization",
        })?;
        let arena =
            ArtifactModuleBindingArena::declare(&mut object, &plan).map_err(|_| Error::Prepared)?;
        let body_id = arena.definitions[&body_identity].func_id;
        body.func.name = UserFuncName::user(0, body_id.as_u32());
        if body.func.signature.call_conv != CallConv::SystemV {
            return Err(Error::Commitment);
        }
        arena
            .validate_completed_machine_child_clif(body_identity, &body.func, &body_proof)
            .map_err(|_| Error::Prepared)?;
        let mut adapter = emit_integer_entry_adapter(
            &mut object,
            body_id,
            &plan.definitions[&entry_identity].symbol,
        )
        .map_err(|_| Error::Adapter)?;
        adapter.context.func.name = UserFuncName::user(0, adapter.function.as_u32());
        if adapter.function != arena.definitions[&entry_identity].func_id
            || adapter.context.func.signature.call_conv != CallConv::SystemV
        {
            return Err(Error::Commitment);
        }
        let entry_proof =
            super::integer_machine_child_proof::verify_entry(&adapter.context.func, entry_identity)
                .ok_or(Error::Prepared)?;
        arena
            .validate_completed_machine_child_clif(
                entry_identity,
                &adapter.context.func,
                &entry_proof,
            )
            .map_err(|_| Error::Prepared)?;
        object
            .define_function(body_id, &mut body)
            .map_err(|_| Error::Artifact {
                stage: "integer body definition",
            })?;
        object
            .define_function(adapter.function, &mut adapter.context)
            .map_err(|_| Error::Artifact {
                stage: "entry adapter definition",
            })?;
        let product = object.finish();
        let mut buffer = BoundedObjectBuffer::new(Some(max_object_bytes));
        let emission = product.object.emit(&mut buffer);
        let (bytes, _) = buffer.finish(emission).map_err(|_| Error::Artifact {
            stage: "object emission",
        })?;
        let inspected =
            inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new()).map_err(|_| {
                Error::Artifact {
                    stage: "object inspection",
                }
            })?;
        let manifest =
            artifact_manifest_from_inspection(&key, &bytes, &plan, &inspected).map_err(|_| {
                Error::Artifact {
                    stage: "manifest construction",
                }
            })?;
        let machine_child_proof = body_proof
            .seal_object(entry_proof, key.digest(), &bytes)
            .ok_or(Error::Prepared)?;
        Ok(EmittedIntegerTextArtifact {
            machine_child_proof,
            artifact: StaticModuleArtifact {
                object: bytes,
                manifest,
            },
            statepoints,
            scalar_binary_sites,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_scalar_binary_body_seals_its_finished_object() {
        let bif_table = BifTable::new();
        let beam = dreamvm_loader::parse_beam(include_bytes!(
            "../../../dreamvm-test-fixtures/fixtures/subsys_binparse.beam"
        ))
        .expect("committed parser fixture parses");
        let module = dreamvm_ir::lower(&beam, &bif_table).expect("parser fixture lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "walk")
            })
            .expect("parser field walk exists");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
                .expect("actual dense BIF catalog"),
        };
        let prepared =
            PreparedIntegerTextArtifactBuild::prepare(&module, head, &bif_table, runtime)
                .expect("source-bound scalar body prepares");
        assert_eq!(prepared.scalar_binary_sites.len(), 1);
        assert!(prepared.scalar_binary_sites[0].is_fused_start_and_match());
        assert_eq!(
            prepared.key().dimensions().product,
            crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT
        );
        let emitted = prepared.emit(1024 * 1024).expect("closed object emits");
        assert!(!emitted.scalar_binary_sites.is_empty());
        emitted
            .artifact
            .manifest
            .validate_object(&emitted.artifact.object)
            .expect("the finished object matches its manifest");
        assert!(emitted.machine_child_proof.matches(&emitted.artifact));
        let mut changed = emitted.artifact;
        changed.object[0] ^= 1;
        assert!(!emitted.machine_child_proof.matches(&changed));
    }

    #[test]
    fn real_fib_prepared_integer_product_emits_exact_owned_packet_and_closed_object() {
        let bif_table = BifTable::new();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fib"))
            .expect("committed BEAM fixture parses");
        let module = dreamvm_ir::lower(&repr, &bif_table).expect("real fixture lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "fib")
            })
            .expect("real fib entry");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
                .expect("actual dense BIF catalog"),
        };
        let prepared =
            PreparedIntegerTextArtifactBuild::prepare(&module, head, &bif_table, runtime)
                .expect("actual integer provider prepares");
        // The existing integer product has no authority for foreign calls.
        // Imports alone cannot detect a pointer call, including dead code.
        let mut backend = baseline_object_module(prepared.key()).expect("object backend");
        let arena = ArtifactModuleBindingArena::declare(&mut backend, &prepared.prepared.consumer)
            .expect("integer declarations bind");
        for identity in [prepared.entry_identity, prepared.body_identity] {
            for unreachable in [false, true] {
                let bound = &arena.definitions[&identity];
                let mut function = Function::with_name_signature(
                    UserFuncName::user(0, bound.func_id.as_u32()),
                    bound.signature.clone(),
                );
                let mut context = FunctionBuilderContext::new();
                let mut builder = FunctionBuilder::new(&mut function, &mut context);
                let entry = builder.create_block();
                builder.append_block_params_for_function_params(entry);
                builder.switch_to_block(entry);
                if unreachable {
                    let result = builder.ins().iconst(I32, 0);
                    builder.ins().return_(&[result]);
                    let dead = builder.create_block();
                    builder.switch_to_block(dead);
                }
                let signature = builder.import_signature(Signature::new(CallConv::SystemV));
                let pointer = builder.ins().iconst(I64, 1);
                let call = builder.ins().call_indirect(signature, pointer, &[]);
                let result = builder.ins().iconst(I32, 0);
                builder.ins().return_(&[result]);
                builder.seal_all_blocks();
                builder.finalize();
                for opcode in [
                    cranelift_codegen::ir::Opcode::CallIndirect,
                    cranelift_codegen::ir::Opcode::ReturnCall,
                    cranelift_codegen::ir::Opcode::ReturnCallIndirect,
                    cranelift_codegen::ir::Opcode::TryCall,
                    cranelift_codegen::ir::Opcode::TryCallIndirect,
                ] {
                    // Tamper the opcode without supplying a producer witness.
                    // Rejection must precede any interpretation of call data.
                    let cranelift_codegen::ir::InstructionData::CallIndirect {
                        opcode: emitted,
                        ..
                    } = &mut function.dfg.insts[call]
                    else {
                        panic!("the actual pointer call keeps its instruction format");
                    };
                    *emitted = opcode;
                    assert!(matches!(
                        arena.validate_completed_clif(identity, &function),
                        Err(ArtifactConsumerError::UnsupportedIntegerCall {
                            definition,
                            opcode: rejected,
                        }) if definition == identity && rejected == opcode
                    ));
                }
                // Detached instructions are absent from layout traversal but
                // still belong to the completed DFG inventory.
                function.layout.remove_inst(call);
                assert!(matches!(
                    arena.validate_completed_clif(identity, &function),
                    Err(ArtifactConsumerError::UnsupportedIntegerCall { .. })
                ));
            }
        }
        let key = prepared.key().clone();
        let fingerprint = *prepared.statepoints().fingerprint();
        let emitted = prepared
            .emit(1024 * 1024)
            .expect("actual closed object emits");
        assert_eq!(*emitted.statepoints.fingerprint(), fingerprint);
        assert_eq!(
            key.execution_word_integer_fingerprints()
                .expect("selected commitments")
                .0,
            Fingerprint::new(fingerprint)
        );
        assert_eq!(emitted.artifact.manifest.definitions().len(), 2);
        assert!(!emitted.artifact.object.is_empty());
        emitted
            .artifact
            .manifest
            .validate_object(&emitted.artifact.object)
            .expect("selected manifest independently validates");
        drop(module);
        assert!(!emitted.statepoints.execution().is_empty());
    }
    #[test]
    fn real_scalar_leaf_emits_exact_owned_packet_and_closed_object() {
        let bif_table = BifTable::new();
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
                .expect("committed BEAM fixture parses");
        let module = dreamvm_ir::lower(&repr, &bif_table).expect("real fixture lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "add")
            })
            .expect("real scalar leaf entry");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
                .expect("actual dense BIF catalog"),
        };
        let caller_repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_a"))
                .expect("committed external caller parses");
        let caller = dreamvm_ir::lower(&caller_repr, &bif_table).expect("external caller lowers");
        let caller_head = caller
            .functions
            .iter()
            .find(|function| {
                caller
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "run")
            })
            .expect("actual external-call recurrence");
        let caller_prepared = PreparedIntegerTextArtifactBuild::prepare(
            &caller,
            caller_head,
            &bif_table,
            runtime.clone(),
        )
        .expect("external-call loop prepares its own packet");
        assert!(caller_prepared.statepoints().has_external_calls());
        let prepared =
            PreparedIntegerTextArtifactBuild::prepare(&module, head, &bif_table, runtime)
                .expect("actual integer provider prepares");
        let key = prepared.key().clone();
        assert!(!prepared.statepoints().has_external_calls());
        let fingerprint = *prepared.statepoints().fingerprint();
        let emitted = prepared
            .emit(1024 * 1024)
            .expect("actual closed object emits");
        assert_eq!(*emitted.statepoints.fingerprint(), fingerprint);
        assert_eq!(
            key.execution_word_integer_fingerprints()
                .expect("selected commitments")
                .0,
            Fingerprint::new(fingerprint)
        );
        assert_eq!(emitted.artifact.manifest.definitions().len(), 2);
        assert!(!emitted.artifact.object.is_empty());
        emitted
            .artifact
            .manifest
            .validate_object(&emitted.artifact.object)
            .expect("selected manifest independently validates");
        drop(module);
        assert!(!emitted.statepoints.execution().is_empty());
    }

    #[test]
    fn real_external_caller_emits_owned_v2_dispatch_obligations() {
        let bif_table = BifTable::new();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "jit_callext_native_a",
        ))
        .expect("committed BEAM fixture parses");
        let module = dreamvm_ir::lower(&repr, &bif_table).expect("real fixture lowers");
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "hot")
            })
            .expect("real scalar leaf entry");
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
                .expect("actual dense BIF catalog"),
        };
        let prepared =
            PreparedIntegerTextArtifactBuild::prepare(&module, head, &bif_table, runtime)
                .expect("actual integer provider prepares");
        assert!(prepared.statepoints().has_external_calls());
        assert_eq!(
            prepared
                .statepoints()
                .sites()
                .iter()
                .filter(|site| prepared
                    .statepoints()
                    .external_call(site.source())
                    .is_some())
                .count(),
            4
        );
        let key = prepared.key().clone();
        let fingerprint = *prepared.statepoints().fingerprint();
        let emitted = prepared
            .emit(1024 * 1024)
            .expect("actual closed object emits");
        assert_eq!(*emitted.statepoints.fingerprint(), fingerprint);
        assert_eq!(
            key.execution_word_integer_fingerprints()
                .expect("selected commitments")
                .0,
            Fingerprint::new(fingerprint)
        );
        assert_eq!(emitted.artifact.manifest.definitions().len(), 2);
        assert!(!emitted.artifact.object.is_empty());
        emitted
            .artifact
            .manifest
            .validate_object(&emitted.artifact.object)
            .expect("selected manifest independently validates");
        drop(module);
        assert!(!emitted.statepoints.execution().is_empty());
    }

    #[test]
    fn closed_local_helper_loop_prepares_two_member_body_while_guard_wrapper_refuses() {
        use dreamvm_ir::{Instruction, Label, ModuleValue, Operand, Register};
        let bif_table = BifTable::new();
        let runtime = RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
                .expect("actual dense BIF catalog"),
        };

        // 1. Preserve jit_tailchain:run/1 guard-wrapper refusal.
        let tailchain_beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_tailchain"))
                .expect("committed jit_tailchain parses");
        let tailchain =
            dreamvm_ir::lower(&tailchain_beam, &bif_table).expect("jit_tailchain lowers");
        let wrapper = tailchain
            .functions
            .iter()
            .find(|f| tailchain.atom(f.name).is_some_and(|a| a.as_str() == "run") && f.arity == 1)
            .expect("jit_tailchain:run/1 exists");
        assert!(
            PreparedIntegerTextArtifactBuild::prepare(
                &tailchain,
                wrapper,
                &bif_table,
                runtime.clone()
            )
            .is_err(),
            "acyclic guard wrapper into tail cycle must remain refused"
        );
        // 2. Verify self-tail loop `rm(N, Acc) -> rm(N - 1, id(N))` calling closed local `id/1`
        //    compiles to a verified 2-member artifact. Lower a fresh DreamModule before any
        //    entry_ip_index OnceLock initialization so appended functions are indexed cleanly.
        let mut module =
            dreamvm_ir::lower(&tailchain_beam, &bif_table).expect("fresh jit_tailchain lowers");
        let wrapper_name = module.functions[0].name;
        let sub_bif = bif_table
            .lookup("erlang", "-", 2)
            .expect("erlang:-/2 exists");
        let id_fn_label = Label(9001);
        let rm_fn_label = Label(9003);
        let rm_done_label = Label(9004);
        let id_start = module.instructions.len();
        module.label_offsets.insert(Label(9000), id_start);
        module.instructions.push(Instruction::Label { n: 9000 });
        module.instructions.push(Instruction::FuncInfo {
            module: module.name,
            function: wrapper_name,
            arity: 1,
        });
        let id_entry = module.instructions.len();
        module.label_offsets.insert(id_fn_label, id_entry);
        module.instructions.push(Instruction::Label { n: 9001 });
        module.instructions.push(Instruction::Return);

        let rm_start = module.instructions.len();
        module.label_offsets.insert(Label(9002), rm_start);
        module.instructions.push(Instruction::Label { n: 9002 });
        module.instructions.push(Instruction::FuncInfo {
            module: module.name,
            function: wrapper_name,
            arity: 2,
        });
        let rm_entry = module.instructions.len();
        module.label_offsets.insert(rm_fn_label, rm_entry);
        module.instructions.push(Instruction::Label { n: 9003 });
        module.instructions.push(Instruction::IsEqExact {
            fail: rm_done_label,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Box::new(ModuleValue::Small(0))),
        });
        module.instructions.push(Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        });
        module.instructions.push(Instruction::Return);
        let rm_cont = module.instructions.len();
        module.label_offsets.insert(rm_done_label, rm_cont);
        module.instructions.push(Instruction::Label { n: 9004 });
        module.instructions.push(Instruction::GcBif2 {
            fail: Label(0),
            live: 1,
            bif: sub_bif,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Box::new(ModuleValue::Small(1))),
            dst: Register::X(1),
        });
        module.instructions.push(Instruction::Allocate {
            stack_need: 1,
            live: 2,
        });
        module.instructions.push(Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::Y(0),
        });
        module.instructions.push(Instruction::Call {
            arity: 1,
            label: id_fn_label,
        });
        module.instructions.push(Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        });
        module.instructions.push(Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        });
        module.instructions.push(Instruction::Deallocate { n: 1 });
        module.instructions.push(Instruction::CallOnly {
            arity: 2,
            label: rm_fn_label,
        });
        module.functions.push(dreamvm_ir::FunctionIr {
            name: wrapper_name,
            arity: 1,
            entry: id_fn_label,
        });
        module.functions.push(dreamvm_ir::FunctionIr {
            name: wrapper_name,
            arity: 2,
            entry: rm_fn_label,
        });
        let rm_head = module.functions.last().expect("rm/2 added");
        let raw_draft =
            lower_execution_word_integer_body(&module, rm_head, &bif_table, CallConv::SystemV);
        assert!(
            raw_draft.is_ok(),
            "raw lower_execution_word_integer_body failed: {:?}",
            raw_draft.err()
        );
        let prepared =
            PreparedIntegerTextArtifactBuild::prepare(&module, rm_head, &bif_table, runtime)
                .expect("closed local helper loop prepares");
        assert_eq!(prepared.statepoints().execution().len(), 2);
        let emitted = prepared.emit(1024 * 1024).expect("closed object emits");
        emitted
            .artifact
            .manifest
            .validate_object(&emitted.artifact.object)
            .expect("manifest validates");
        assert!(emitted.machine_child_proof.matches(&emitted.artifact));
    }
}
