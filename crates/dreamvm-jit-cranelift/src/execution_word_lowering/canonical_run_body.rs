//! Cranelift control for a canonical-state run.
//!
//! This draft is not executable authority. It must pass an independent walk of
//! the completed function, then object inspection and exact binding.

use super::canonical_run_control::{CanonicalRunOperation, CanonicalRunSource};
use super::canonical_run_entry_adapter::{
    CanonicalRunHelpers, CanonicalRunPrefix, CanonicalTargetView,
};
use core::mem::offset_of;
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData,
    condcodes::IntCC,
    types::{I32, I64},
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::Module;
use dreamvm_bif_erlang::SelectedSmallArithmeticOperator as ScalarOp;
use dreamvm_ir::Register;
use dreamvm_native_code::CanonicalRunOutcome;
use dreamvm_native_statepoint::TransactionScalarInput;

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
    context.func.signature.params.extend([
        AbiParam::new(I64),
        AbiParam::new(I64),
        AbiParam::new(I32),
    ]);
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
        let next = if index + 1 == blocks.len() {
            invalid
        } else {
            builder.create_block()
        };
        let equal = builder.ins().icmp_imm(IntCC::Equal, selected, index as i64);
        builder.ins().brif(equal, block, &[], next, &[]);
        if next != invalid {
            builder.switch_to_block(next);
        }
    }
    if blocks.is_empty() {
        builder.ins().jump(invalid, &[]);
    }
    for (index, source) in sources.iter().enumerate() {
        builder.switch_to_block(blocks[index]);
        let ordinal = builder.ins().iconst(I32, i64::from(source.ordinal));
        let ip = builder.ins().iconst(I32, i64::from(source.ip));
        let unpaid = builder.ins().iconst(I32, 0);
        builder.ins().store(
            MemFlagsData::new(),
            ordinal,
            run,
            offset_of!(CanonicalRunPrefix, source_ordinal) as i32,
        );
        builder.ins().store(
            MemFlagsData::new(),
            ip,
            run,
            offset_of!(CanonicalRunPrefix, source_ip) as i32,
        );
        builder.ins().store(
            MemFlagsData::new(),
            unpaid,
            run,
            offset_of!(CanonicalRunPrefix, paid_phase) as i32,
        );
        if let CanonicalRunOperation::Scalar {
            operator,
            inputs,
            destination,
            live,
        } = source.operation
        {
            if let Some(next) = source
                .successor
                .filter(|_| source.debit == 0)
                .and_then(|next| blocks.get(next as usize).copied())
            {
                let mut encoded = [0u32; 2];
                let mut kinds = 0u32;
                for (index, input) in inputs.into_iter().enumerate() {
                    match input {
                        TransactionScalarInput::Register(Register::X(reg)) => {
                            encoded[index] = u32::from(reg)
                        }
                        TransactionScalarInput::Register(Register::Y(reg)) => {
                            encoded[index] = (1 << 31) | u32::from(reg)
                        }
                        TransactionScalarInput::Small(value) => {
                            kinds |= 1 << index;
                            let value = builder.ins().iconst(I64, value);
                            builder.ins().store(
                                MemFlagsData::new(),
                                value,
                                run,
                                (offset_of!(CanonicalRunPrefix, scalar_inputs) + index * 8) as i32,
                            );
                        }
                    }
                }
                let helper = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (offset_of!(CanonicalRunPrefix, helpers)
                        + offset_of!(CanonicalRunHelpers, scalar_prepare))
                        as i32,
                );
                let mut sig = object.make_signature();
                sig.call_conv = CallConv::SystemV;
                sig.params.extend([
                    AbiParam::new(I64),
                    AbiParam::new(I64),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                ]);
                sig.returns.push(AbiParam::new(I32));
                let sig = builder.import_signature(sig);
                let left_arg = builder.ins().iconst(I32, i64::from(encoded[0]));
                let right_arg = builder.ins().iconst(I32, i64::from(encoded[1]));
                let kinds = builder.ins().iconst(I32, i64::from(kinds));
                let call = builder.ins().call_indirect(
                    sig,
                    helper,
                    &[run, code, ordinal, left_arg, right_arg, kinds],
                );
                let outcome = builder.inst_results(call)[0];
                let ready = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::Continue as i64,
                );
                let calculate = builder.create_block();
                let refused = builder.create_block();
                builder.ins().brif(ready, calculate, &[], refused, &[]);
                builder.switch_to_block(refused);
                builder.ins().return_(&[outcome]);
                builder.switch_to_block(calculate);
                let left = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    offset_of!(CanonicalRunPrefix, scalar_inputs) as i32,
                );
                let right = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (offset_of!(CanonicalRunPrefix, scalar_inputs) + 8) as i32,
                );
                let value = match operator {
                    ScalarOp::Add => builder.ins().iadd(left, right),
                    ScalarOp::Subtract => builder.ins().isub(left, right),
                    ScalarOp::Multiply => builder.ins().imul(left, right),
                    ScalarOp::BitAnd => builder.ins().band(left, right),
                    ScalarOp::BitOr => builder.ins().bor(left, right),
                    ScalarOp::BitXor => builder.ins().bxor(left, right),
                    ScalarOp::Divide | ScalarOp::Remainder => {
                        unreachable!("source qualification excludes division")
                    }
                };
                let biased = builder
                    .ins()
                    .iadd_imm(value, -dreamvm_term::fixnum::FIXNUM_MIN);
                let mut fits = builder.ins().icmp_imm(
                    IntCC::UnsignedLessThanOrEqual,
                    biased,
                    dreamvm_term::fixnum::FIXNUM_MAX - dreamvm_term::fixnum::FIXNUM_MIN,
                );
                if operator == ScalarOp::Multiply {
                    let high = builder.ins().smulhi(left, right);
                    let sign = builder.ins().sshr_imm(value, 63);
                    let wide_fits = builder.ins().icmp(IntCC::Equal, high, sign);
                    fits = builder.ins().band(fits, wide_fits);
                }
                let publish = builder.create_block();
                let overflow = builder.create_block();
                builder.ins().brif(fits, publish, &[], overflow, &[]);
                builder.switch_to_block(overflow);
                let before = builder
                    .ins()
                    .iconst(I32, CanonicalRunOutcome::BeforeSource as i64);
                builder.ins().return_(&[before]);
                builder.switch_to_block(publish);
                builder.ins().store(
                    MemFlagsData::new(),
                    value,
                    run,
                    offset_of!(CanonicalRunPrefix, scalar_result) as i32,
                );
                let helper = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (offset_of!(CanonicalRunPrefix, helpers)
                        + offset_of!(CanonicalRunHelpers, scalar_publish))
                        as i32,
                );
                let mut sig = object.make_signature();
                sig.call_conv = CallConv::SystemV;
                sig.params.extend([
                    AbiParam::new(I64),
                    AbiParam::new(I64),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                ]);
                sig.returns.push(AbiParam::new(I32));
                let sig = builder.import_signature(sig);
                let dst = builder.ins().iconst(I32, i64::from(destination));
                let live = builder.ins().iconst(I32, i64::from(live));
                let call =
                    builder
                        .ins()
                        .call_indirect(sig, helper, &[run, code, ordinal, dst, live]);
                let outcome = builder.inst_results(call)[0];
                let completed = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::Continue as i64,
                );
                let escaped = builder.create_block();
                builder.ins().brif(completed, next, &[], escaped, &[]);
                builder.switch_to_block(escaped);
                builder.ins().return_(&[outcome]);
                continue;
            }
        }
        if let CanonicalRunOperation::LocalTail {
            label,
            arity,
            entry: target_entry,
        } = source.operation
        {
            if let Some(next) = blocks.get(target_entry as usize).copied() {
                let helper = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (offset_of!(CanonicalRunPrefix, helpers)
                        + offset_of!(CanonicalRunHelpers, local_tail_prepare))
                        as i32,
                );
                let mut sig = object.make_signature();
                sig.call_conv = CallConv::SystemV;
                sig.params.extend([
                    AbiParam::new(I64),
                    AbiParam::new(I64),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                ]);
                sig.returns.push(AbiParam::new(I32));
                let sig = builder.import_signature(sig);
                let label = builder.ins().iconst(I32, i64::from(label));
                let arity = builder.ins().iconst(I32, i64::from(arity));
                let prepare =
                    builder
                        .ins()
                        .call_indirect(sig, helper, &[run, code, ordinal, label, arity]);
                let outcome = builder.inst_results(prepare)[0];
                let ready = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::TailReady as i64,
                );
                let target_check = builder.create_block();
                let escaped = builder.create_block();
                builder.ins().brif(ready, target_check, &[], escaped, &[]);
                builder.switch_to_block(escaped);
                builder.ins().return_(&[outcome]);
                builder.switch_to_block(target_check);
                let target = offset_of!(CanonicalRunPrefix, target);
                let target_code = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (target + offset_of!(CanonicalTargetView, code)) as i32,
                );
                let target_ordinal = builder.ins().load(
                    I32,
                    MemFlagsData::new(),
                    run,
                    (target + offset_of!(CanonicalTargetView, ordinal)) as i32,
                );
                let same_code = builder.ins().icmp(IntCC::Equal, target_code, code);
                let same_entry =
                    builder
                        .ins()
                        .icmp_imm(IntCC::Equal, target_ordinal, i64::from(target_entry));
                let same_target = builder.ins().band(same_code, same_entry);
                let handoff = builder.create_block();
                builder.ins().brif(same_target, next, &[], handoff, &[]);
                builder.switch_to_block(handoff);
                let tail_ready = builder
                    .ins()
                    .iconst(I32, CanonicalRunOutcome::TailReady as i64);
                builder.ins().return_(&[tail_ready]);
                continue;
            }
        }
        if let CanonicalRunOperation::CrossTail { label, arity }
        | CanonicalRunOperation::ExternalTail {
            coordinate: label,
            arity,
        } = source.operation
        {
            let helper_offset =
                if matches!(source.operation, CanonicalRunOperation::ExternalTail { .. }) {
                    offset_of!(CanonicalRunHelpers, external_tail_prepare)
                } else {
                    offset_of!(CanonicalRunHelpers, local_tail_prepare)
                };
            let helper = builder.ins().load(
                I64,
                MemFlagsData::new(),
                run,
                (offset_of!(CanonicalRunPrefix, helpers) + helper_offset) as i32,
            );
            let mut sig = object.make_signature();
            sig.call_conv = CallConv::SystemV;
            sig.params.extend([
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I32),
                AbiParam::new(I32),
                AbiParam::new(I32),
            ]);
            sig.returns.push(AbiParam::new(I32));
            let sig = builder.import_signature(sig);
            let label = builder.ins().iconst(I32, i64::from(label));
            let arity = builder.ins().iconst(I32, i64::from(arity));
            let call =
                builder
                    .ins()
                    .call_indirect(sig, helper, &[run, code, ordinal, label, arity]);
            let outcome = builder.inst_results(call)[0];
            builder.ins().return_(&[outcome]);
            continue;
        }
        if let CanonicalRunOperation::Wait { start } = source.operation {
            let helper = builder.ins().load(
                I64,
                MemFlagsData::new(),
                run,
                (offset_of!(CanonicalRunPrefix, helpers) + offset_of!(CanonicalRunHelpers, wait))
                    as i32,
            );
            let mut sig = object.make_signature();
            sig.call_conv = CallConv::SystemV;
            sig.params.extend([
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I32),
                AbiParam::new(I32),
            ]);
            sig.returns.push(AbiParam::new(I32));
            let sig = builder.import_signature(sig);
            let start = builder.ins().iconst(I32, i64::from(start));
            let call = builder
                .ins()
                .call_indirect(sig, helper, &[run, code, ordinal, start]);
            let outcome = builder.inst_results(call)[0];
            builder.ins().return_(&[outcome]);
            continue;
        }
        if source.operation == CanonicalRunOperation::Return {
            let helper = builder.ins().load(
                I64,
                MemFlagsData::new(),
                run,
                (offset_of!(CanonicalRunPrefix, helpers)
                    + offset_of!(CanonicalRunHelpers, return_restore)) as i32,
            );
            let mut sig = object.make_signature();
            sig.call_conv = CallConv::SystemV;
            sig.params
                .extend([AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]);
            sig.returns.push(AbiParam::new(I32));
            let sig = builder.import_signature(sig);
            let call = builder
                .ins()
                .call_indirect(sig, helper, &[run, code, ordinal]);
            let outcome = builder.inst_results(call)[0];
            builder.ins().return_(&[outcome]);
            continue;
        }
        let call = match source.operation {
            CanonicalRunOperation::LocalCall { label, arity } => Some((
                offset_of!(CanonicalRunHelpers, local_call_prepare),
                label,
                arity,
            )),
            CanonicalRunOperation::ExternalCall { coordinate, arity } => Some((
                offset_of!(CanonicalRunHelpers, external_call_prepare),
                coordinate,
                arity,
            )),
            CanonicalRunOperation::FunCall { register, arity } => Some((
                offset_of!(CanonicalRunHelpers, fun_call_prepare),
                register,
                arity,
            )),
            _ => None,
        };
        if let Some((helper_offset, target, arity)) = call {
            if let Some(next) = source
                .successor
                .and_then(|next| blocks.get(next as usize).copied())
            {
                let helper = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (offset_of!(CanonicalRunPrefix, helpers) + helper_offset) as i32,
                );
                let mut sig = object.make_signature();
                sig.call_conv = CallConv::SystemV;
                sig.params.extend([
                    AbiParam::new(I64),
                    AbiParam::new(I64),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                    AbiParam::new(I32),
                ]);
                sig.returns.push(AbiParam::new(I32));
                let sig = builder.import_signature(sig);
                let target = builder.ins().iconst(I32, i64::from(target));
                let arity = builder.ins().iconst(I32, i64::from(arity));
                let prepare =
                    builder
                        .ins()
                        .call_indirect(sig, helper, &[run, code, ordinal, target, arity]);
                let outcome = builder.inst_results(prepare)[0];
                let ready = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::CallReady as i64,
                );
                let call_child = builder.create_block();
                let prepare_escape = builder.create_block();
                builder
                    .ins()
                    .brif(ready, call_child, &[], prepare_escape, &[]);
                builder.switch_to_block(prepare_escape);
                builder.ins().return_(&[outcome]);
                builder.switch_to_block(call_child);
                let target = offset_of!(CanonicalRunPrefix, target);
                let entry = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (target + offset_of!(CanonicalTargetView, entry)) as i32,
                );
                let child_code = builder.ins().load(
                    I64,
                    MemFlagsData::new(),
                    run,
                    (target + offset_of!(CanonicalTargetView, code)) as i32,
                );
                let child_ordinal = builder.ins().load(
                    I32,
                    MemFlagsData::new(),
                    run,
                    (target + offset_of!(CanonicalTargetView, ordinal)) as i32,
                );
                let mut sig = object.make_signature();
                sig.call_conv = CallConv::SystemV;
                sig.params
                    .extend([AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]);
                sig.returns.push(AbiParam::new(I32));
                let sig = builder.import_signature(sig);
                let child =
                    builder
                        .ins()
                        .call_indirect(sig, entry, &[run, child_code, child_ordinal]);
                let outcome = builder.inst_results(child)[0];
                let restored = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::ReturnRestored as i64,
                );
                let tail_check = builder.create_block();
                builder.ins().brif(restored, next, &[], tail_check, &[]);
                builder.switch_to_block(tail_check);
                let tail_ready = builder.ins().icmp_imm(
                    IntCC::Equal,
                    outcome,
                    CanonicalRunOutcome::TailReady as i64,
                );
                let child_escape = builder.create_block();
                builder
                    .ins()
                    .brif(tail_ready, call_child, &[], child_escape, &[]);
                builder.switch_to_block(child_escape);
                builder.ins().return_(&[outcome]);
                continue;
            }
        }
        let selected_leaf = match source.operation {
            CanonicalRunOperation::SelfBif {
                coordinate,
                destination,
            } => Some((
                offset_of!(CanonicalRunHelpers, self_bif),
                vec![u64::from(coordinate), u64::from(destination)],
                false,
            )),
            CanonicalRunOperation::SelectVal {
                source,
                table_coordinate,
            } => Some((
                offset_of!(CanonicalRunHelpers, select_val),
                vec![u64::from(source), u64::from(table_coordinate)],
                false,
            )),
            CanonicalRunOperation::IsTuple { source, fail } => Some((
                offset_of!(CanonicalRunHelpers, is_tuple),
                vec![u64::from(source), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::IsNonemptyList { source, fail } => Some((
                offset_of!(CanonicalRunHelpers, is_nonempty_list),
                vec![u64::from(source), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::IsReference { source, fail } => Some((
                offset_of!(CanonicalRunHelpers, is_reference),
                vec![u64::from(source), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::TestArity {
                source,
                arity,
                fail,
            } => Some((
                offset_of!(CanonicalRunHelpers, test_arity),
                vec![u64::from(source), u64::from(arity), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::IsLt {
                left,
                right,
                kinds,
                fail,
            } => Some((
                offset_of!(CanonicalRunHelpers, is_lt),
                vec![
                    u64::from(left),
                    u64::from(right),
                    u64::from(kinds),
                    u64::from(fail),
                ],
                false,
            )),
            CanonicalRunOperation::SelectTupleArity {
                source,
                table_coordinate,
            } => Some((
                offset_of!(CanonicalRunHelpers, select_tuple_arity),
                vec![u64::from(source), u64::from(table_coordinate)],
                false,
            )),
            CanonicalRunOperation::IsInteger { source, fail } => Some((
                offset_of!(CanonicalRunHelpers, is_integer),
                vec![u64::from(source), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::IsNil { source, fail } => Some((
                offset_of!(CanonicalRunHelpers, is_nil),
                vec![u64::from(source), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::IsGe {
                left,
                right,
                kinds,
                fail,
            } => Some((
                offset_of!(CanonicalRunHelpers, is_ge),
                vec![
                    u64::from(left),
                    u64::from(right),
                    u64::from(kinds),
                    u64::from(fail),
                ],
                false,
            )),
            CanonicalRunOperation::MoveLiteral {
                coordinate,
                destination,
            } => Some((
                offset_of!(CanonicalRunHelpers, move_literal),
                vec![u64::from(coordinate), u64::from(destination)],
                false,
            )),
            CanonicalRunOperation::LoopRec { destination, fail } => Some((
                offset_of!(CanonicalRunHelpers, loop_rec),
                vec![u64::from(destination), u64::from(fail)],
                false,
            )),
            CanonicalRunOperation::LoopRecEnd { start } => Some((
                offset_of!(CanonicalRunHelpers, loop_rec_end),
                vec![u64::from(start)],
                false,
            )),
            CanonicalRunOperation::RemoveMessage => Some((
                offset_of!(CanonicalRunHelpers, remove_message),
                vec![],
                false,
            )),
            CanonicalRunOperation::Send => {
                Some((offset_of!(CanonicalRunHelpers, send), vec![], false))
            }
            CanonicalRunOperation::IsEqExact {
                left,
                right,
                kinds,
                fail,
            } => Some((
                offset_of!(CanonicalRunHelpers, is_eq_exact),
                vec![
                    u64::from(left),
                    u64::from(right),
                    u64::from(kinds),
                    u64::from(fail),
                ],
                false,
            )),
            CanonicalRunOperation::TaggedTuple {
                source,
                arity,
                tag_coordinate,
                fail,
            } => Some((
                offset_of!(CanonicalRunHelpers, tagged_tuple),
                vec![
                    u64::from(source),
                    u64::from(arity),
                    u64::from(tag_coordinate),
                    u64::from(fail),
                ],
                false,
            )),
            CanonicalRunOperation::PutTuple {
                destination,
                operand_coordinate,
            } => Some((
                offset_of!(CanonicalRunHelpers, put_tuple),
                vec![u64::from(destination), u64::from(operand_coordinate)],
                false,
            )),
            CanonicalRunOperation::Label => {
                Some((offset_of!(CanonicalRunHelpers, label), vec![], false))
            }
            CanonicalRunOperation::Line => {
                Some((offset_of!(CanonicalRunHelpers, line), vec![], false))
            }
            CanonicalRunOperation::Allocate { slots, live } => Some((
                offset_of!(CanonicalRunHelpers, allocate),
                vec![u64::from(slots), u64::from(live)],
                false,
            )),
            CanonicalRunOperation::AllocateHeap { slots, words, live } => Some((
                offset_of!(CanonicalRunHelpers, allocate_heap),
                vec![u64::from(slots), u64::from(words), u64::from(live)],
                false,
            )),
            CanonicalRunOperation::GetList { source, head, tail } => Some((
                offset_of!(CanonicalRunHelpers, get_list),
                vec![u64::from(source), u64::from(head), u64::from(tail)],
                false,
            )),
            CanonicalRunOperation::PutList {
                head,
                tail,
                destination,
                kinds,
            } => Some((
                offset_of!(CanonicalRunHelpers, put_list),
                vec![
                    u64::from(head),
                    u64::from(tail),
                    u64::from(destination),
                    u64::from(kinds),
                ],
                false,
            )),
            CanonicalRunOperation::Deallocate { slots } => Some((
                offset_of!(CanonicalRunHelpers, deallocate),
                vec![u64::from(slots)],
                false,
            )),
            CanonicalRunOperation::TestHeap { words, live } => Some((
                offset_of!(CanonicalRunHelpers, test_heap),
                vec![u64::from(words), u64::from(live)],
                false,
            )),
            CanonicalRunOperation::TryBegin { y, handler } => Some((
                offset_of!(CanonicalRunHelpers, try_begin),
                vec![u64::from(y), u64::from(handler)],
                false,
            )),
            CanonicalRunOperation::TryEnd { y } => Some((
                offset_of!(CanonicalRunHelpers, try_end),
                vec![u64::from(y)],
                false,
            )),
            CanonicalRunOperation::Move {
                source,
                destination,
            } => Some((
                offset_of!(CanonicalRunHelpers, move_value),
                vec![u64::from(source), u64::from(destination)],
                false,
            )),
            CanonicalRunOperation::Swap { left, right } => Some((
                offset_of!(CanonicalRunHelpers, swap),
                vec![u64::from(left), u64::from(right)],
                false,
            )),
            CanonicalRunOperation::TupleElement {
                source,
                index,
                destination,
            } => Some((
                offset_of!(CanonicalRunHelpers, get_tuple_element),
                vec![u64::from(source), u64::from(index), u64::from(destination)],
                false,
            )),
            CanonicalRunOperation::InitYregs { mask } => Some((
                offset_of!(CanonicalRunHelpers, init_yregs),
                vec![mask],
                true,
            )),
            _ => None,
        };
        let successor = source
            .successor
            .and_then(|next| blocks.get(next as usize).copied());
        let failure = source
            .failure
            .and_then(|next| blocks.get(next as usize).copied());
        let is_select = matches!(
            source.operation,
            CanonicalRunOperation::SelectVal { .. }
                | CanonicalRunOperation::SelectTupleArity { .. }
        );
        let branch_valid = !is_select
            || source
                .select_targets
                .iter()
                .all(|&(_, target)| blocks.get(target as usize).is_some());
        if let Some((offset, operands, mask)) = selected_leaf.filter(|_| {
            (source.debit == 0
                || (source.debit == 1 && matches!(source.operation, CanonicalRunOperation::Send)))
                && (successor.is_some() || is_select)
                && branch_valid
        }) {
            let pointer_offset = offset_of!(CanonicalRunPrefix, helpers) + offset;
            let helper = builder
                .ins()
                .load(I64, MemFlagsData::new(), run, pointer_offset as i32);
            let mut signature = object.make_signature();
            signature.call_conv = CallConv::SystemV;
            signature
                .params
                .extend([AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]);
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
            let completed =
                builder
                    .ins()
                    .icmp_imm(IntCC::Equal, outcome, CanonicalRunOutcome::Continue as i64);
            let escaped = builder.create_block();
            let success = builder.create_block();
            builder.ins().brif(completed, success, &[], escaped, &[]);
            builder.switch_to_block(escaped);
            builder.ins().return_(&[outcome]);
            builder.switch_to_block(success);
            if is_select {
                let selected = builder.ins().load(
                    I32,
                    MemFlagsData::new(),
                    run,
                    offset_of!(CanonicalRunPrefix, predicate) as i32,
                );
                for &(index, target) in &source.select_targets {
                    let next = builder.create_block();
                    let equal = builder
                        .ins()
                        .icmp_imm(IntCC::Equal, selected, i64::from(index));
                    builder
                        .ins()
                        .brif(equal, blocks[target as usize], &[], next, &[]);
                    builder.switch_to_block(next);
                }
                let bad = builder
                    .ins()
                    .iconst(I32, CanonicalRunOutcome::ProtocolError as i64);
                builder.ins().return_(&[bad]);
            } else if matches!(
                source.operation,
                CanonicalRunOperation::TaggedTuple { .. }
                    | CanonicalRunOperation::IsEqExact { .. }
                    | CanonicalRunOperation::LoopRec { .. }
                    | CanonicalRunOperation::IsTuple { .. }
                    | CanonicalRunOperation::IsNonemptyList { .. }
                    | CanonicalRunOperation::IsReference { .. }
                    | CanonicalRunOperation::TestArity { .. }
                    | CanonicalRunOperation::IsLt { .. }
                    | CanonicalRunOperation::IsInteger { .. }
                    | CanonicalRunOperation::IsNil { .. }
                    | CanonicalRunOperation::IsGe { .. }
            ) {
                let predicate = builder.ins().load(
                    I32,
                    MemFlagsData::new(),
                    run,
                    offset_of!(CanonicalRunPrefix, predicate) as i32,
                );
                let pass = builder.ins().icmp_imm(IntCC::NotEqual, predicate, 0);
                let failed = failure.unwrap_or_else(|| builder.create_block());
                builder
                    .ins()
                    .brif(pass, successor.expect("checked above"), &[], failed, &[]);
                if failure.is_none() {
                    builder.switch_to_block(failed);
                    let handoff = builder
                        .ins()
                        .iconst(I32, CanonicalRunOutcome::Handoff as i64);
                    builder.ins().return_(&[handoff]);
                }
            } else {
                builder.ins().jump(successor.expect("checked above"), &[]);
            }
        } else {
            let outcome = builder
                .ins()
                .iconst(I32, CanonicalRunOutcome::BeforeSource as i64);
            builder.ins().return_(&[outcome]);
        }
    }
    builder.switch_to_block(invalid);
    let bad = builder
        .ins()
        .iconst(I32, CanonicalRunOutcome::ProtocolError as i64);
    builder.ins().return_(&[bad]);
    builder.seal_all_blocks();
    builder.finalize();
    CanonicalRunBodyDraft { context }
}
