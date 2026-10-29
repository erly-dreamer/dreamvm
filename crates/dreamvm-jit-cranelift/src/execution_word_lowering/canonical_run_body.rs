//! Cranelift control for a canonical-state run.
//!
//! This draft is not executable authority. It must pass an independent walk of
//! the completed function, then object inspection and exact binding.

use super::canonical_run_control::{CanonicalRunOperation, CanonicalRunSource};
use super::canonical_run_entry_adapter::{CanonicalRunHelpers, CanonicalRunPrefix};
use core::mem::offset_of;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, types::{I32, I64}, condcodes::IntCC};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::Module;
use dreamvm_native_code::CanonicalRunOutcome;

/// An unfinished draft, retained for the completed-function consumer.
pub(crate) struct CanonicalRunBodyDraft {
    pub(crate) context: cranelift_codegen::Context,
}

/// Emit the first source-bound register leaves. Other sources escape before
/// execution until their complete control and semantic consumer is emitted.
pub(crate) fn lower_canonical_run(
    object: &mut cranelift_object::ObjectModule,
    sources: &[CanonicalRunSource],
) -> CanonicalRunBodyDraft {
    let mut context = object.make_context();
    context.func.signature.call_conv = CallConv::SystemV;
    context.func.signature.params.extend([AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]);
    context.func.signature.returns.push(AbiParam::new(I32));
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let invalid = builder.create_block();
    let blocks: Vec<_> = sources.iter().map(|_| builder.create_block()).collect();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let run = builder.block_params(entry)[0];
    let code = builder.block_params(entry)[1];
    let selected = builder.block_params(entry)[2];
    for (index, &block) in blocks.iter().enumerate() {
        let next = if index + 1 == blocks.len() { invalid } else { builder.create_block() };
        let equal = builder.ins().icmp_imm(IntCC::Equal, selected, index as i64);
        builder.ins().brif(equal, block, &[], next, &[]);
        if next != invalid { builder.switch_to_block(next); }
    }
    if blocks.is_empty() { builder.ins().jump(invalid, &[]); }
    for (index, source) in sources.iter().enumerate() {
        builder.switch_to_block(blocks[index]);
        let ordinal = builder.ins().iconst(I32, i64::from(source.ordinal));
        let ip = builder.ins().iconst(I32, i64::from(source.ip));
        let unpaid = builder.ins().iconst(I32, 0);
        builder.ins().store(MemFlagsData::new(), ordinal, run, offset_of!(CanonicalRunPrefix, source_ordinal) as i32);
        builder.ins().store(MemFlagsData::new(), ip, run, offset_of!(CanonicalRunPrefix, source_ip) as i32);
        builder.ins().store(MemFlagsData::new(), unpaid, run, offset_of!(CanonicalRunPrefix, paid_phase) as i32);
        let selected_leaf = match source.operation {
            CanonicalRunOperation::Move { source, destination } => Some((offset_of!(CanonicalRunHelpers, move_value), vec![u64::from(source), u64::from(destination)], false)),
            CanonicalRunOperation::Swap { left, right } => Some((offset_of!(CanonicalRunHelpers, swap), vec![u64::from(left), u64::from(right)], false)),
            CanonicalRunOperation::TupleElement { source, index, destination } => Some((offset_of!(CanonicalRunHelpers, get_tuple_element), vec![u64::from(source), u64::from(index), u64::from(destination)], false)),
            CanonicalRunOperation::InitYregs { mask } => Some((offset_of!(CanonicalRunHelpers, init_yregs), vec![mask], true)),
            _ => None,
        };
        let successor = source.successor.and_then(|next| blocks.get(next as usize).copied());
        if let Some((offset, operands, mask)) = selected_leaf.filter(|_| source.debit == 0 && successor.is_some()) {
            let pointer_offset = offset_of!(CanonicalRunPrefix, helpers) + offset;
            let helper = builder.ins().load(I64, MemFlagsData::new(), run, pointer_offset as i32);
            let mut signature = object.make_signature();
            signature.call_conv = CallConv::SystemV;
            signature.params.extend([AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]);
            let mut arguments = vec![run, code, ordinal];
            for operand in operands {
                let ty = if mask { I64 } else { I32 };
                signature.params.push(AbiParam::new(ty));
                arguments.push(builder.ins().iconst(ty, operand as i64));
            }
            signature.returns.push(AbiParam::new(I32));
            let sig = builder.import_signature(signature);
            let call = builder.ins().call_indirect(sig, helper, &arguments);
            let outcome = builder.inst_results(call)[0];
            let completed = builder.ins().icmp_imm(IntCC::Equal, outcome, CanonicalRunOutcome::Continue as i64);
            let escaped = builder.create_block();
            builder.ins().brif(completed, successor.expect("checked above"), &[], escaped, &[]);
            builder.switch_to_block(escaped);
            builder.ins().return_(&[outcome]);
        } else {
            let outcome = builder.ins().iconst(I32, CanonicalRunOutcome::BeforeSource as i64);
            builder.ins().return_(&[outcome]);
        }
    }
    builder.switch_to_block(invalid);
    let bad = builder.ins().iconst(I32, CanonicalRunOutcome::ProtocolError as i64);
    builder.ins().return_(&[bad]);
    builder.seal_all_blocks();
    builder.finalize();
    CanonicalRunBodyDraft { context }
}
