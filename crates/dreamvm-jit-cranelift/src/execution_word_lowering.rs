//! Execution-word lowering for bounded fused local integer recursion.
//!
//! The compiler checks real current-bank publications, reloads, reduction debits
//! and repeated parked-parent records against exact semantic IR. The consuming
//! integer-body seam retains that canonical packet before codegen rewrites the
//! Context. A closed local entry adapter supplies the actual context fields.
//!
//! Runtime heap qualification, exact generation binding, consumed RunLease and
//! executable-product admission still govern invocation. Compiler receipts and
//! passive physical prefixes do not grant any of those authorities.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use dreamvm_native_statepoint::InitializedIntegerWords as InitializedWords;

use dreamvm_ir::{
    DreamModule, FrameState, FunctionFacts, FunctionIr, Instruction, InstructionOffset,
    InstructionReachability, Label, Register,
};

#[cfg(feature = "borrowed-loop-jit")]
pub(crate) mod borrowed_loop;
#[cfg(feature = "borrowed-loop-jit")]
pub(crate) mod borrowed_loop_body;
#[cfg(feature = "borrowed-loop-jit")]
pub(crate) mod borrowed_loop_entry_adapter;
pub(crate) mod entry_adapter;
mod integer_body;
pub(crate) mod term_control;
pub(crate) mod term_entry_adapter;
pub(crate) use integer_body::{IntegerBodyDraft, lower_integer_body};

// Initial publication support is bounded independently of the later native
// admission policy. These limits keep this exact dataflow proof small.
const REGISTER_LIMIT: usize = 128;

/// Emitted publication and its actual physical copy inventory.
pub(crate) struct RecursiveCallPublicationDraft {
    pub(crate) plan: RecursiveCallPublicationPlan,
    pub(crate) context: Context,
}

/// Draft control outcome, never a persistent native-product discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum RecursiveCallPoll {
    Continue = 0,
    Yield = 1,
    Interrupt = 2,
}

/// One actual emitted copy into process-owned word publication storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecursiveCallWordStore {
    pub(crate) source: Register,
    pub(crate) spill_word: u32,
}

/// Exact physical publication layout for an unexecuted local member call.
///
/// The full initialized Y frame is preserved, including words whose logical
/// liveness may end later. This is storage evidence, not an invented sparse
/// root mask. A later descriptor verifier must qualify each runtime root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecursiveCallPublicationPlan {
    pub(crate) source: InstructionOffset,
    pub(crate) target: Label,
    pub(crate) tail: bool,
    pub(crate) words: Vec<RecursiveCallWordStore>,
    pub(crate) reductions_word: u32,
    pub(crate) interrupt_word: u32,
    pub(crate) source_word: u32,
    pub(crate) spill_words: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RecursiveCallPublicationError {
    #[error("execution-word publication requires an admitted fused recursion SCC")]
    NotRecursion,
    #[error("execution-word publication requires a local call")]
    NotLocalCall,
    #[error("execution-word call does not target its exact recursion members")]
    NonmemberCall,
    #[error("execution-word tail call retains a Y frame")]
    TailFrame,
    #[error("execution-word call argument extent exceeds the register namespace")]
    RegisterExtent,
    #[error("execution-word publication offset cannot be represented")]
    Offset,
    #[error("execution-word publication storage reservation failed")]
    Storage,
    #[error("execution-word publication needs exact semantic function facts")]
    Semantic,
    #[error("execution-word publication opcode lacks initialization evidence")]
    UnsupportedInitialization,
    #[error("execution-word publication word is not proven term-initialized")]
    UninitializedWord,
    #[error("execution-word publication initialization proof exceeds its bound")]
    ProofLimit,
    #[error("execution-word body requires the initial fused small-integer shape")]
    UnsupportedIntegerBody,
}

/// Sealed by the actual must-initialized pass, never by a frame-size observation.
struct InitializedCallWords {
    source: InstructionOffset,
    arity: u32,
    y_words: u16,
}

/// Produce actual cold publication functions for exact local member calls.
///
/// This is a compiler draft, not region admission. The existing fused-region
/// planner supplies its member labels. The initialization pass proves every
/// copied role using outcome-specific semantic CFG transfers; the generated
/// stores are then emitted from those same sealed facts.
pub(crate) fn lower_member_call_publications(
    module: &DreamModule,
    member_entries: &[Label],
    call_conv: CallConv,
) -> Result<Vec<RecursiveCallPublicationDraft>, RecursiveCallPublicationError> {
    let mut members = Vec::new();
    members
        .try_reserve_exact(member_entries.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for entry in member_entries {
        if members.iter().any(|(known, _)| known == entry) {
            return Err(RecursiveCallPublicationError::NonmemberCall);
        }
        let function = module
            .functions
            .iter()
            .find(|function| function.entry == *entry)
            .ok_or(RecursiveCallPublicationError::NonmemberCall)?;
        members.push((function.entry, function.arity));
    }
    let mut drafts = Vec::new();
    for entry in member_entries {
        let function = module
            .functions
            .iter()
            .find(|function| function.entry == *entry)
            .ok_or(RecursiveCallPublicationError::NonmemberCall)?;
        let facts = module
            .analyze_function(function)
            .map_err(|_| RecursiveCallPublicationError::Semantic)?;
        let initialized = initialized_call_words(module, function, &facts)?;
        drafts
            .try_reserve(initialized.len())
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        for proof in initialized {
            let opcode = &module.instructions[proof.source.index()];
            let plan = RecursiveCallPublicationPlan::for_call(opcode, proof, &members)?;
            let context = plan.emit_poll(call_conv)?;
            drafts.push(RecursiveCallPublicationDraft { plan, context });
        }
    }
    Ok(drafts)
}

impl RecursiveCallPublicationPlan {
    /// Construct the physical copy plan from one actual local call and its
    /// compiler-owned initialized frame extent. Member identity includes arity.
    fn for_call(
        instruction: &Instruction,
        initialized: InitializedCallWords,
        members: &[(Label, u32)],
    ) -> Result<Self, RecursiveCallPublicationError> {
        let (arity, target, tail) = match instruction {
            Instruction::Call { arity, label } => (*arity, *label, false),
            Instruction::CallOnly { arity, label } => (*arity, *label, true),
            _ => return Err(RecursiveCallPublicationError::NotLocalCall),
        };
        let InitializedCallWords {
            source,
            arity: proven_arity,
            y_words: initialized_y_words,
        } = initialized;
        if proven_arity != arity {
            return Err(RecursiveCallPublicationError::UninitializedWord);
        }
        if !members.contains(&(target, arity)) {
            return Err(RecursiveCallPublicationError::NonmemberCall);
        }
        if tail && initialized_y_words != 0 {
            return Err(RecursiveCallPublicationError::TailFrame);
        }
        // X(65535) is the final representable register, so a prefix may contain
        // 65536 words even though an individual register index is u16.
        if arity > u32::from(u16::MAX) + 1 {
            return Err(RecursiveCallPublicationError::RegisterExtent);
        }
        let root_words = arity + u32::from(initialized_y_words);
        let mut words = Vec::new();
        words
            .try_reserve_exact(root_words as usize)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        for index in 0..arity {
            words.push(RecursiveCallWordStore {
                source: Register::X(index as u16),
                spill_word: index,
            });
        }
        for index in 0..initialized_y_words {
            words.push(RecursiveCallWordStore {
                source: Register::Y(index),
                spill_word: arity + u32::from(index),
            });
        }
        // These are non-term fields. They are never added to the term inventory.
        let spill_words = root_words + 3;
        byte_offset(spill_words)?;
        i64::try_from(source.index()).map_err(|_| RecursiveCallPublicationError::Offset)?;
        Ok(Self {
            source,
            target,
            tail,
            words,
            reductions_word: root_words,
            interrupt_word: root_words + 1,
            source_word: root_words + 2,
            spill_words,
        })
    }

    /// Emit the fused-call poll and complete cold publication operation.
    ///
    /// Parameters are machine-word lowering inputs: X base, Y base, spill base,
    /// remaining reductions after the completed prefix, observed interrupt epoch,
    /// and current interrupt epoch. They expose no Rust runtime pointer API.
    /// A passing poll performs no loads or stores. A stopped poll copies each
    /// planned word exactly once and publishes the original unexecuted call IP.
    /// The call itself has not been charged or executed by this operation.
    ///
    /// Generated code must be inactive while a later runtime root visitor borrows
    /// the published spill. This draft supplies no such visitor or permission.
    pub(crate) fn emit_poll(
        &self,
        call_conv: CallConv,
    ) -> Result<Context, RecursiveCallPublicationError> {
        let mut context = Context::new();
        context.func.signature.call_conv = call_conv;
        context
            .func
            .signature
            .params
            .extend([AbiParam::new(I64); 6]);
        context.func.signature.returns.push(AbiParam::new(I32));
        let mut frontend = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
        let entry = builder.create_block();
        let running = builder.create_block();
        let stopped = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        let params = builder.block_params(entry);
        let [x_base, y_base, spill_base, reductions, observed, current] = [
            params[0], params[1], params[2], params[3], params[4], params[5],
        ];
        let interrupted = builder.ins().icmp(IntCC::NotEqual, observed, current);
        let exhausted = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, reductions, 0);
        let stop = builder.ins().bor(interrupted, exhausted);
        builder.ins().brif(stop, stopped, &[], running, &[]);

        builder.switch_to_block(running);
        let continue_tag = builder
            .ins()
            .iconst(I32, RecursiveCallPoll::Continue as i64);
        builder.ins().return_(&[continue_tag]);

        builder.switch_to_block(stopped);
        // The enclosing activation must prove these initialized extents before
        // invocation. Default flags make no compiler claim about trusted memory.
        for word in &self.words {
            let (base, index) = match word.source {
                Register::X(index) => (x_base, index),
                Register::Y(index) => (y_base, index),
            };
            let value = builder.ins().load(
                I64,
                MemFlagsData::new(),
                base,
                byte_offset(u32::from(index))?,
            );
            builder.ins().store(
                MemFlagsData::new(),
                value,
                spill_base,
                byte_offset(word.spill_word)?,
            );
        }
        let source = builder.ins().iconst(
            I64,
            i64::try_from(self.source.index())
                .map_err(|_| RecursiveCallPublicationError::Offset)?,
        );
        for (value, word) in [
            (reductions, self.reductions_word),
            (observed, self.interrupt_word),
            (source, self.source_word),
        ] {
            builder
                .ins()
                .store(MemFlagsData::new(), value, spill_base, byte_offset(word)?);
        }
        // Interrupt handling takes precedence while preserving the exact spent
        // reduction budget, so observing it cannot replenish native work.
        let interrupt_tag = builder
            .ins()
            .iconst(I32, RecursiveCallPoll::Interrupt as i64);
        let yield_tag = builder.ins().iconst(I32, RecursiveCallPoll::Yield as i64);
        let exit = builder.ins().select(interrupted, interrupt_tag, yield_tag);
        builder.ins().return_(&[exit]);
        builder.seal_all_blocks();
        builder.finalize();
        Ok(context)
    }
}

/// Prove valid term words across the initial plain integer-call CFG.
/// Allocate's syntactic Y definitions are explicitly excluded: newly allocated
/// NonValue cells cannot become a term-root fact merely through allocation.
fn initialized_call_words(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
) -> Result<Vec<InitializedCallWords>, RecursiveCallPublicationError> {
    Ok(initialized_function_words(module, function, facts)?.calls)
}

struct FunctionInitialization {
    proof: dreamvm_native_statepoint::IntegerRecursionInitialization,
    calls: Vec<InitializedCallWords>,
}

fn initialized_function_words(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
) -> Result<FunctionInitialization, RecursiveCallPublicationError> {
    let proof = dreamvm_native_statepoint::prove_integer_recursion_initialization(module, function)
        .map_err(|error| match error {
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::Storage => RecursiveCallPublicationError::Storage,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::ProofLimit => RecursiveCallPublicationError::ProofLimit,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::UnsupportedInitialization => RecursiveCallPublicationError::UnsupportedInitialization,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::Semantic => RecursiveCallPublicationError::Semantic,
        })?;
    if proof.execution() != &facts.compiler_execution_ir() {
        return Err(RecursiveCallPublicationError::Semantic);
    }
    let range = facts.instruction_range();
    let start = range.start.index();
    let count = facts.instructions().len();
    let mut proofs = Vec::new();
    proofs
        .try_reserve_exact(count)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for (local, initialized) in proof.states().iter().enumerate() {
        let Some(initialized) = *initialized else {
            continue;
        };
        let source = InstructionOffset::new(start + local);
        let arity = match module.instructions[source.index()] {
            Instruction::Call { arity, .. } | Instruction::CallOnly { arity, .. } => arity,
            _ => continue,
        };
        let InstructionReachability::Reachable(state) = &facts.instructions()[local].reachability
        else {
            return Err(RecursiveCallPublicationError::Semantic);
        };
        if state.active_handler.is_some() {
            return Err(RecursiveCallPublicationError::UnsupportedInitialization);
        }
        let y_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots,
        };
        if arity as usize > REGISTER_LIMIT || usize::from(y_words) > REGISTER_LIMIT {
            return Err(RecursiveCallPublicationError::ProofLimit);
        }
        if !(0..arity).all(|index| initialized.contains(Register::X(index as u16)))
            || !(0..y_words).all(|index| initialized.contains(Register::Y(index)))
        {
            return Err(RecursiveCallPublicationError::UninitializedWord);
        }
        proofs.push(InitializedCallWords {
            source,
            arity,
            y_words,
        });
    }
    Ok(FunctionInitialization {
        proof,
        calls: proofs,
    })
}

fn byte_offset(word: u32) -> Result<i32, RecursiveCallPublicationError> {
    word.checked_mul(8)
        .and_then(|bytes| i32::try_from(bytes).ok())
        .ok_or(RecursiveCallPublicationError::Offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::ir::Opcode;
    use cranelift_codegen::settings;
    use cranelift_module::{Linkage, Module, default_libcall_names};
    use cranelift_object::{ObjectBuilder, ObjectModule};
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;

    fn fixture_plans(fixture: &str) -> Vec<RecursiveCallPublicationPlan> {
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        let representation = parse_beam(bytes).expect("committed real BEAM fixture");
        let module = lower(&representation, &BifTable::new()).expect("fixture lowers");
        let head_name = match fixture {
            "fib" => "fib",
            "jit_tailchain" => "ping",
            _ => panic!("fixture has no selected recursion head"),
        };
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == head_name)
            })
            .expect("actual selected recursion head");
        crate::compiler::lower_execution_word_recursion_publications(
            &module,
            head,
            &BifTable::new(),
            CallConv::SystemV,
        )
        .expect("real fixture initialization and publication emission")
        .into_iter()
        .map(|draft| draft.plan)
        .collect()
    }

    #[test]
    fn fib_publishes_original_calls_and_saved_y_words() {
        let plans = fixture_plans("fib");
        let recursive: Vec<_> = plans.iter().filter(|plan| !plan.tail).collect();
        assert!(!recursive.is_empty());
        assert!(recursive.iter().any(|plan| {
            plan.words
                .iter()
                .any(|word| matches!(word.source, Register::Y(_)))
        }));
        for plan in recursive {
            let context = plan
                .emit_poll(CallConv::SystemV)
                .expect("publication lowers");
            let flags = settings::Flags::new(settings::builder());
            cranelift_codegen::verify_function(&context.func, &flags)
                .expect("real generated CLIF passes the independent verifier");
            let opcodes: Vec<_> = context
                .func
                .layout
                .blocks()
                .flat_map(|block| context.func.layout.block_insts(block))
                .map(|inst| context.func.dfg.insts[inst].opcode())
                .collect();
            assert_eq!(
                opcodes.iter().filter(|&&op| op == Opcode::Load).count(),
                plan.words.len()
            );
            assert_eq!(
                opcodes.iter().filter(|&&op| op == Opcode::Store).count(),
                plan.words.len() + 3
            );
            assert!(!opcodes.contains(&Opcode::Call));
            assert_eq!(plan.spill_words, plan.words.len() as u32 + 3);
        }
    }

    #[test]
    fn real_tail_chain_has_no_parent_y_spill() {
        let plans = fixture_plans("jit_tailchain");
        assert!(plans.iter().any(|plan| plan.tail));
        for plan in plans.iter().filter(|plan| plan.tail) {
            assert!(
                plan.words
                    .iter()
                    .all(|word| matches!(word.source, Register::X(_)))
            );
            let context = plan.emit_poll(CallConv::SystemV).expect("tail poll lowers");
            let flags = settings::Flags::new(settings::builder());
            cranelift_codegen::verify_function(&context.func, &flags).expect("tail poll verifies");
        }
    }

    #[test]
    fn real_recursive_call_publication_emits_machine_object() {
        let plan = fixture_plans("fib")
            .into_iter()
            .find(|plan| !plan.tail)
            .expect("fib has a recursive call");
        let isa = cranelift_native::builder()
            .expect("supported host ISA")
            .finish(settings::Flags::new(settings::builder()))
            .expect("host ISA configuration");
        let call_conv = isa.default_call_conv();
        let backend = ObjectBuilder::new(isa, "word_call_publication", default_libcall_names())
            .expect("object backend");
        let mut module = ObjectModule::new(backend);
        let mut context = plan.emit_poll(call_conv).expect("word publication CLIF");
        let function = module
            .declare_function(
                "word_call_publication",
                Linkage::Export,
                &context.func.signature,
            )
            .expect("draft declaration");
        module
            .define_function(function, &mut context)
            .expect("real machine lowering");
        let bytes = module.finish().emit().expect("real object emission");
        assert!(!bytes.is_empty());
        // This is inspectable object evidence. No loader, native product,
        // executable mapping, generation binding or invocation is constructed.
    }

    #[test]
    fn publication_refuses_wrong_member_arity_and_live_tail_frame() {
        let call = Instruction::CallOnly {
            arity: 1,
            label: Label(2),
        };
        assert_eq!(
            RecursiveCallPublicationPlan::for_call(
                &call,
                InitializedCallWords {
                    source: InstructionOffset::new(4),
                    arity: 1,
                    y_words: 0
                },
                &[(Label(2), 2)]
            ),
            Err(RecursiveCallPublicationError::NonmemberCall),
        );
        assert_eq!(
            RecursiveCallPublicationPlan::for_call(
                &call,
                InitializedCallWords {
                    source: InstructionOffset::new(4),
                    arity: 1,
                    y_words: 1
                },
                &[(Label(2), 1)]
            ),
            Err(RecursiveCallPublicationError::TailFrame),
        );
    }

    #[test]
    fn allocation_alone_cannot_prove_term_initialized_y_words() {
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("fib"))
            .expect("committed real fixture");
        let mut module = lower(&representation, &BifTable::new()).expect("fixture lowers");
        let mut removed = false;
        for instruction in &mut module.instructions {
            if matches!(
                instruction,
                Instruction::Move {
                    dst: Register::Y(_),
                    ..
                }
            ) {
                // Constructed mutation isolates the invalid-cell invariant;
                // ordinary acceptance tests above use the original BEAM bytes.
                *instruction = Instruction::Line { index: 0 };
                removed = true;
            }
        }
        assert!(
            removed,
            "fib writes its saved Y terms before recursive calls"
        );
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == "fib")
            })
            .expect("fib recursion head");
        assert!(matches!(
            crate::compiler::lower_execution_word_recursion_publications(
                &module,
                head,
                &BifTable::new(),
                CallConv::SystemV,
            ),
            Err(RecursiveCallPublicationError::UninitializedWord),
        ));
    }
}

#[cfg(feature = "scoped-term-control-jit")]
pub(crate) mod term_invocation;
