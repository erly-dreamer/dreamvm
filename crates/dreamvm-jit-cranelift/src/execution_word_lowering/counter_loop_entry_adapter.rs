//! Independent physical ABI 3.1 prefixes for the counter-loop product.
//!
//! These prefixes contain only the original interpreter scope, immutable
//! source/BIF commitments, and a short-lived helper. Term words and native
//! resource pointers remain inside the scope.

use core::mem::offset_of;
use core::sync::atomic::AtomicU64;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I16, I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Inst, InstBuilder, InstructionData, MemFlagsData, Value, ValueDef,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_interp::{
    LatencyPolicy, NativeCounterLoopBifBinding, NativeCounterLoopInvocationScope,
};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::CounterLoopPlan;

pub(crate) type CounterLoopOperationHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'plan, 'table> extern "C" fn(
        *mut CounterLoopRuntimePrefix<'outer>,
        *const CounterLoopCodePrefix<'plan>,
        *mut CounterLoopFramePrefix<
            'outer,
            'services,
            'scope,
            'loan,
            'heap,
            'plan,
            'table,
        >,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct CounterLoopRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) operation: CounterLoopOperationHelper,
    pub(crate) interrupt: &'epoch AtomicU64,
}

/// One immutable packet joins generic source proof to the exact selected BIF.
#[repr(C)]
pub(crate) struct CounterLoopCodePacket<'plan> {
    pub(crate) plan: &'plan CounterLoopPlan,
    pub(crate) bif: &'plan NativeCounterLoopBifBinding,
}

#[repr(C)]
pub(crate) struct CounterLoopCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) packet: &'plan CounterLoopCodePacket<'plan>,
}

#[repr(C)]
pub(crate) struct CounterLoopFramePrefix<
    'outer,
    'services,
    'scope,
    'loan,
    'heap,
    'plan,
    'table,
> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'outer mut NativeCounterLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'plan,
        'table,
        LatencyPolicy,
    >,
}

type ConcreteFrame =
    CounterLoopFramePrefix<'static, 'static, 'static, 'static, 'static, 'static, 'static>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct CounterLoopPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) operation: usize,
    pub(crate) interrupt: usize,
    pub(crate) packet: usize,
    pub(crate) lender: usize,
}

pub(crate) fn counter_loop_prefix_geometry() -> CounterLoopPrefixGeometry {
    CounterLoopPrefixGeometry {
        runtime: AbiLayout::of::<CounterLoopRuntimePrefix<'static>>(),
        code: AbiLayout::of::<CounterLoopCodePrefix<'static>>(),
        frame: AbiLayout::of::<ConcreteFrame>(),
        operation: offset_of!(CounterLoopRuntimePrefix<'static>, operation),
        interrupt: offset_of!(CounterLoopRuntimePrefix<'static>, interrupt),
        packet: offset_of!(CounterLoopCodePrefix<'static>, packet),
        lender: offset_of!(ConcreteFrame, lender),
    }
}

/// ABI 3.1 requirements derived from the actual counter-loop prefix types.
pub(crate) fn counter_loop_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};

    let geometry = counter_loop_prefix_geometry();
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 1),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(AbiKind::RUNTIME_CTX, geometry.runtime),
        requirement(AbiKind::CODE_CTX, geometry.code),
        requirement(AbiKind::NATIVE_FRAME, geometry.frame),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

/// Bind ABI 3.1 to these concrete prefixes and the emitted two-boundary loop.
pub(crate) fn counter_loop_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(b"DREAM.term-control.counter-loop.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
    let requirements = counter_loop_provider_requirements();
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
    let geometry = counter_loop_prefix_geometry();
    for offset in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset() + AbiVersion::major_offset(),
        AbiHeader::version_offset() + AbiVersion::minor_offset(),
        AbiHeader::layout_offset() + AbiLayout::size_offset(),
        AbiHeader::layout_offset() + AbiLayout::align_offset(),
        geometry.operation,
        geometry.interrupt,
        geometry.packet,
        geometry.lender,
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    // SystemV: entry 3 pointers, body 4 pointers, operation thunk 4 pointers
    // and one operation ordinal. The helper has 3 context pointers and one
    // result/status word. Pointer and scalar widths remain independently bound.
    for value in [1_u64, 3, 4, 5, 4, 3, 1, 64, 32, 8, 2, 3] {
        digest.update(value.to_le_bytes());
    }
    for protocol in [
        b"operation:prepare_iteration,counter_call,finish_iteration".as_slice(),
        b"body:prepare-once,counter-call,finish,backedge-to-counter-call".as_slice(),
        b"status:continue=0,stop=1,protocol-failure=2".as_slice(),
        b"effect:CallExt-only,after-effect-resume=unpaid-GcBif2".as_slice(),
    ] {
        digest.update((protocol.len() as u64).to_le_bytes());
        digest.update(protocol);
    }
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

pub(crate) struct CounterLoopEntryAdapterDraft {
    pub(crate) context: Context,
    pub(crate) function: FuncId,
    pub(crate) body_call: Inst,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopEntryAdapterError {
    #[error("ABI 3.1 entry requires a closed local loop body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

/// Emit the actual three-context ABI 3.1 entry into its generated loop body.
#[allow(
    clippy::result_large_err,
    reason = "retain the original module error inline without another allocation"
)]
pub(crate) fn emit_counter_loop_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
    version: AbiVersion,
) -> Result<CounterLoopEntryAdapterDraft, CounterLoopEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let signature = &declaration.signature;
    if version != AbiVersion::new(3, 1)
        || object.target_config().pointer_type() != I64
        || signature.call_conv != CallConv::SystemV
        || signature.params != [AbiParam::new(I64); 4]
        || signature.returns != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(CounterLoopEntryAdapterError::UnsupportedSignature);
    }
    let geometry = counter_loop_prefix_geometry();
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
    let mut valid = check_counter_loop_header(
        &mut builder,
        runtime,
        AbiKind::RUNTIME_CTX,
        version,
        geometry.runtime,
    );
    for (address, kind, layout) in [
        (code, AbiKind::CODE_CTX, geometry.code),
        (frame, AbiKind::NATIVE_FRAME, geometry.frame),
    ] {
        let next = check_counter_loop_header(&mut builder, address, kind, version, layout);
        valid = builder.ins().band(valid, next);
    }
    builder.ins().brif(valid, load, &[], refused, &[]);
    builder.switch_to_block(load);
    let operation = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, geometry.operation as i32);
    let interrupt = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, geometry.interrupt as i32);
    let packet = builder
        .ins()
        .load(I64, MemFlagsData::new(), code, geometry.packet as i32);
    let lender = builder
        .ins()
        .load(I64, MemFlagsData::new(), frame, geometry.lender as i32);
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, operation, 0);
    for address in [interrupt, packet, lender] {
        let next = builder.ins().icmp_imm(IntCC::NotEqual, address, 0);
        present = builder.ins().band(present, next);
    }
    builder.ins().brif(present, call, &[], refused, &[]);
    builder.switch_to_block(call);
    let body_call = builder
        .ins()
        .call(body_ref, &[runtime, code, frame, operation]);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(refused);
    let result = builder.ins().iconst(
        I32,
        super::counter_loop::BODY_PROTOCOL_FAILURE,
    );
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    let function_ir = &context.func;
    let entry_block = function_ir
        .layout
        .entry_block()
        .ok_or(CounterLoopEntryAdapterError::UnsupportedSignature)?;
    let arguments = function_ir.dfg.block_params(entry_block);
    let calls: Vec<_> = function_ir
        .layout
        .blocks()
        .flat_map(|block| function_ir.layout.block_insts(block))
        .filter(|inst| {
            matches!(
                function_ir.dfg.insts[*inst].opcode(),
                cranelift_codegen::ir::Opcode::Call
                    | cranelift_codegen::ir::Opcode::CallIndirect
            )
        })
        .collect();
    let body_arguments = function_ir.dfg.inst_args(body_call);
    let helper_load = body_arguments
        .get(3)
        .and_then(|value| match function_ir.dfg.value_def(*value) {
            ValueDef::Result(instruction, _) => Some(instruction),
            _ => None,
        });
    let helper_load_matches = helper_load.is_some_and(|instruction| {
        let InstructionData::Load { arg, offset, .. } = function_ir.dfg.insts[instruction] else {
            return false;
        };
        arguments.first().is_some_and(|runtime| arg == *runtime)
            && i32::from(offset) == geometry.operation as i32
    });
    if arguments.len() != 3
        || calls != [body_call]
        || body_arguments.len() != 4
        || body_arguments[..3] != arguments[..]
        || !helper_load_matches
    {
        return Err(CounterLoopEntryAdapterError::UnsupportedSignature);
    }
    Ok(CounterLoopEntryAdapterDraft {
        context,
        function,
        body_call,
    })
}

fn check_counter_loop_header(
    builder: &mut FunctionBuilder<'_>,
    address: Value,
    kind: AbiKind,
    version: AbiVersion,
    layout: AbiLayout,
) -> Value {
    let magic = builder.ins().load(
        I64,
        MemFlagsData::new(),
        address,
        AbiHeader::magic_offset() as i32,
    );
    let mut valid =
        builder
            .ins()
            .icmp_imm(IntCC::Equal, magic, u64::from_le_bytes(ABI_MAGIC) as i64);
    for (offset, ty, expected) in [
        (AbiHeader::kind_offset(), I32, i64::from(kind.get())),
        (
            AbiHeader::version_offset() + AbiVersion::major_offset(),
            I16,
            i64::from(version.major()),
        ),
        (
            AbiHeader::version_offset() + AbiVersion::minor_offset(),
            I16,
            i64::from(version.minor()),
        ),
        (
            AbiHeader::layout_offset() + AbiLayout::size_offset(),
            I32,
            i64::from(layout.size()),
        ),
        (
            AbiHeader::layout_offset() + AbiLayout::align_offset(),
            I32,
            i64::from(layout.align()),
        ),
    ] {
        let actual = builder
            .ins()
            .load(ty, MemFlagsData::new(), address, offset as i32);
        let equal = builder.ins().icmp_imm(IntCC::Equal, actual, expected);
        valid = builder.ins().band(valid, equal);
    }
    valid
}
