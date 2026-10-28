//! Physical ABI for the scoped transaction entry and its lexical lender.

use core::mem::offset_of;
use core::sync::atomic::{AtomicBool, AtomicU64};

use dreamvm_interp::NativeTransactionInvocationScope;
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::TransactionPlan;

pub(crate) type TransactionOperationHelper =
    for<'outer, 'scope, 'dispatch, 'ctx, 'term_scope, 'plan> extern "C" fn(
        *mut TransactionRuntimePrefix<'outer>,
        *const TransactionCodePrefix<'plan>,
        *mut TransactionFramePrefix<'outer, 'scope, 'dispatch, 'ctx, 'term_scope, 'plan>,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct TransactionRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) operation: TransactionOperationHelper,
    pub(crate) code_epoch: &'epoch AtomicU64,
    pub(crate) trace_generation: &'epoch AtomicU64,
    pub(crate) debugger_attached: &'epoch AtomicBool,
    pub(crate) expected_epoch: u64,
    pub(crate) expected_trace_generation: u64,
}

#[repr(C)]
pub(crate) struct TransactionCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) plan: &'plan TransactionPlan,
}

#[repr(C)]
pub(crate) struct TransactionFramePrefix<'outer, 'scope, 'dispatch, 'ctx, 'term_scope, 'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) lender:
        &'outer mut NativeTransactionInvocationScope<'scope, 'dispatch, 'ctx, 'term_scope, 'plan>,
    pub(crate) inputs: [i64; 2],
    pub(crate) result: i64,
    pub(crate) source_ordinal: u32,
    pub(crate) prefix_ordinal: u32,
    pub(crate) paid_phase: u32,
    pub(crate) operation_phase: u32,
    pub(crate) reductions: i32,
    pub(crate) instruction_steps: u32,
    pub(crate) input_mask: u32,
    pub(crate) prepared_ordinal: u32,
    pub(crate) result_mask: u32,
    pub(crate) preemptible: u32,
    pub(crate) allocation_pressure: u32,
    pub(crate) step_cap: u32,
}

type ConcreteFrame = TransactionFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;

pub(crate) fn transaction_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 5),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(
            AbiKind::RUNTIME_CTX,
            AbiLayout::of::<TransactionRuntimePrefix<'static>>(),
        ),
        requirement(
            AbiKind::CODE_CTX,
            AbiLayout::of::<TransactionCodePrefix<'static>>(),
        ),
        requirement(AbiKind::NATIVE_FRAME, AbiLayout::of::<ConcreteFrame>()),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

/// Bind actual field geometry and the four-argument operation protocol.
pub(crate) fn transaction_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.scoped-transaction.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
    let requirements = transaction_provider_requirements();
    for requirement in [
        requirements.runtime_ctx(),
        requirements.code_ctx(),
        requirements.native_frame(),
    ] {
        for value in [
            u64::from(requirement.kind.get()),
            u64::from(requirement.minimum_version.major()),
            u64::from(requirement.minimum_version.minor()),
            u64::from(requirement.minimum_layout.size()),
            u64::from(requirement.minimum_layout.align()),
        ] {
            digest.update(value.to_le_bytes());
        }
    }
    for offset in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset() + AbiVersion::major_offset(),
        AbiHeader::version_offset() + AbiVersion::minor_offset(),
        AbiHeader::layout_offset() + AbiLayout::size_offset(),
        AbiHeader::layout_offset() + AbiLayout::align_offset(),
        offset_of!(TransactionRuntimePrefix<'static>, operation),
        offset_of!(TransactionRuntimePrefix<'static>, code_epoch),
        offset_of!(TransactionRuntimePrefix<'static>, trace_generation),
        offset_of!(TransactionRuntimePrefix<'static>, debugger_attached),
        offset_of!(TransactionRuntimePrefix<'static>, expected_epoch),
        offset_of!(TransactionRuntimePrefix<'static>, expected_trace_generation),
        offset_of!(TransactionCodePrefix<'static>, plan),
        offset_of!(ConcreteFrame, lender),
        offset_of!(ConcreteFrame, inputs),
        offset_of!(ConcreteFrame, result),
        offset_of!(ConcreteFrame, source_ordinal),
        offset_of!(ConcreteFrame, prefix_ordinal),
        offset_of!(ConcreteFrame, paid_phase),
        offset_of!(ConcreteFrame, operation_phase),
        offset_of!(ConcreteFrame, reductions),
        offset_of!(ConcreteFrame, instruction_steps),
        offset_of!(ConcreteFrame, input_mask),
        offset_of!(ConcreteFrame, prepared_ordinal),
        offset_of!(ConcreteFrame, result_mask),
        offset_of!(ConcreteFrame, preemptible),
        offset_of!(ConcreteFrame, allocation_pressure),
        offset_of!(ConcreteFrame, step_cap),
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    digest.update(b"system-v:entry(ptr,ptr,ptr)->u32;operation(ptr,ptr,ptr,u32)->u32\0");
    digest.update(b"two-i64-inputs;one-i64-result;i32-reductions;u32-steps-and-masks\0");
    digest.update(b"poll:preemptible,allocation-pressure,step-cap\0");
    digest.update(b"phase:prepare=0,publish=1,frontier=2\0");
    digest.update(b"result:completed=0,prepared=1,deopt=2,yield=3,interrupt=4,handoff=5,pending=6,terminal=7,panicked=8,entry-refused=9,protocol=4294967295\0");
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum TransactionEntryAdapterError {
    #[error("transaction entry requires a closed SystemV body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] cranelift_module::ModuleError),
}

/// Emit the closed three-context entry after validating the actual ABI prefixes.
pub(crate) fn emit_transaction_entry_adapter(
    object: &mut cranelift_object::ObjectModule,
    body: cranelift_module::FuncId,
    name: &str,
) -> Result<(cranelift_codegen::Context, cranelift_module::FuncId), TransactionEntryAdapterError> {
    use cranelift_codegen::ir::{
        AbiParam, InstBuilder, MemFlagsData,
        condcodes::IntCC,
        types::{I32, I64},
    };
    use cranelift_codegen::isa::CallConv;
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_module::{Linkage, Module};
    let declaration = object.declarations().get_function_decl(body);
    if object.target_config().pointer_type() != I64
        || declaration.signature.call_conv != CallConv::SystemV
        || declaration.signature.params
            != [
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I32),
            ]
        || declaration.signature.returns != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(TransactionEntryAdapterError::UnsupportedSignature);
    }
    let mut context = object.make_context();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));
    let function = object.declare_function(name, Linkage::Export, &context.func.signature)?;
    let body_ref = object.declare_func_in_func(body, &mut context.func);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let headers = builder.create_block();
    let load = builder.create_block();
    let call = builder.create_block();
    let refused = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let runtime = builder.block_params(entry)[0];
    let code = builder.block_params(entry)[1];
    let frame = builder.block_params(entry)[2];
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, runtime, 0);
    for address in [code, frame] {
        let next = builder.ins().icmp_imm(IntCC::NotEqual, address, 0);
        present = builder.ins().band(present, next);
    }
    builder.ins().brif(present, headers, &[], refused, &[]);
    builder.switch_to_block(headers);
    let requirements = transaction_provider_requirements();
    let mut valid = super::term_entry_adapter::check_header(
        &mut builder,
        runtime,
        AbiKind::RUNTIME_CTX,
        AbiVersion::new(3, 5),
        requirements.runtime_ctx().minimum_layout,
    );
    for (address, kind, layout) in [
        (
            code,
            AbiKind::CODE_CTX,
            requirements.code_ctx().minimum_layout,
        ),
        (
            frame,
            AbiKind::NATIVE_FRAME,
            requirements.native_frame().minimum_layout,
        ),
    ] {
        let next = super::term_entry_adapter::check_header(
            &mut builder,
            address,
            kind,
            AbiVersion::new(3, 5),
            layout,
        );
        valid = builder.ins().band(valid, next);
    }
    builder.ins().brif(valid, load, &[], refused, &[]);
    builder.switch_to_block(load);
    let operation = builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        offset_of!(TransactionRuntimePrefix<'static>, operation) as i32,
    );
    let epoch = builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        offset_of!(TransactionRuntimePrefix<'static>, code_epoch) as i32,
    );
    let trace = builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        offset_of!(TransactionRuntimePrefix<'static>, trace_generation) as i32,
    );
    let debugger = builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        offset_of!(TransactionRuntimePrefix<'static>, debugger_attached) as i32,
    );
    let plan = builder.ins().load(
        I64,
        MemFlagsData::new(),
        code,
        offset_of!(TransactionCodePrefix<'static>, plan) as i32,
    );
    let lender = builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        offset_of!(ConcreteFrame, lender) as i32,
    );
    let ordinal = builder.ins().load(
        I32,
        MemFlagsData::new(),
        frame,
        offset_of!(ConcreteFrame, source_ordinal) as i32,
    );
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, operation, 0);
    for address in [epoch, trace, debugger, plan, lender] {
        let next = builder.ins().icmp_imm(IntCC::NotEqual, address, 0);
        present = builder.ins().band(present, next);
    }
    builder.ins().brif(present, call, &[], refused, &[]);
    builder.switch_to_block(call);
    let call = builder
        .ins()
        .call(body_ref, &[runtime, code, frame, operation, ordinal]);
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, 9);
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok((context, function))
}

/// Define the only indirect call in the closed transaction graph.
pub(crate) fn emit_transaction_operation_thunk(
    object: &mut cranelift_object::ObjectModule,
    name: &str,
) -> Result<cranelift_module::FuncId, cranelift_module::ModuleError> {
    use cranelift_codegen::ir::{
        AbiParam, InstBuilder, Signature,
        types::{I32, I64},
    };
    use cranelift_codegen::isa::CallConv;
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_module::{Linkage, Module};

    let mut context = object.make_context();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    context.func.signature.params.push(AbiParam::new(I32));
    context.func.signature.returns.push(AbiParam::new(I32));
    let function = object.declare_function(name, Linkage::Local, &context.func.signature)?;
    let mut signature = Signature::new(CallConv::SystemV);
    signature.params.extend([AbiParam::new(I64); 3]);
    signature.params.push(AbiParam::new(I32));
    signature.returns.push(AbiParam::new(I32));
    let signature = context.func.import_signature(signature);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry).to_vec();
    let call = builder
        .ins()
        .call_indirect(signature, params[0], &params[1..]);
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    object.define_function(function, &mut context)?;
    Ok(function)
}
