//! Private physical contexts consumed by the inactive term entry adapter.
//! General term words remain in the original interpreter lender.

use core::mem::offset_of;
use core::sync::atomic::AtomicU64;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I16, I32, I64};
use cranelift_codegen::ir::{AbiParam, Inst, InstBuilder, MemFlagsData, Value};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_interp::{LatencyPolicy, NativeTermControlInvocationScope};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::TermControlPlan;

/// The helper borrows exactly the contexts supplied to this entry.
/// Its source, debit and poll inputs are independently joined before codegen.
pub(crate) type TermOperationHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'plan> extern "C" fn(
        *mut TermRuntimePrefix<'outer>,
        *const TermCodePrefix<'plan>,
        *mut TermFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'plan>,
        u32,
        u32,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct TermRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) operation: TermOperationHelper,
    // Borrowed from the original epoch Arc retained outside the mutable loan.
    pub(crate) interrupt: &'epoch AtomicU64,
}

#[repr(C)]
pub(crate) struct TermCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) packet: &'plan TermControlPlan,
}

#[repr(C)]
pub(crate) struct TermFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'outer mut NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'plan,
        LatencyPolicy,
    >,
    // Entry nomination is checked against the original process IP by the lender.
    pub(crate) source_ordinal: u32,
}

type ConcreteFrame = TermFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;

pub(crate) struct TermPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) operation: usize,
    pub(crate) interrupt: usize,
    pub(crate) packet: usize,
    pub(crate) lender: usize,
    pub(crate) source_ordinal: usize,
}

pub(crate) fn term_prefix_geometry() -> TermPrefixGeometry {
    TermPrefixGeometry {
        runtime: AbiLayout::of::<TermRuntimePrefix<'static>>(),
        code: AbiLayout::of::<TermCodePrefix<'static>>(),
        frame: AbiLayout::of::<ConcreteFrame>(),
        operation: offset_of!(TermRuntimePrefix<'static>, operation),
        interrupt: offset_of!(TermRuntimePrefix<'static>, interrupt),
        packet: offset_of!(TermCodePrefix<'static>, packet),
        lender: offset_of!(ConcreteFrame, lender),
        source_ordinal: offset_of!(ConcreteFrame, source_ordinal),
    }
}

pub(crate) struct TermEntryAdapterDraft {
    pub(crate) context: Context,
    pub(crate) function: FuncId,
    pub(crate) body_call: Inst,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum TermEntryAdapterError {
    #[error("term entry requires a closed SystemV body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Source(#[from] dreamvm_native_statepoint::TermControlRejection),
    #[error(transparent)]
    Module(#[from] ModuleError),
}

/// Emit the actual three-context call into the closed clause body.
/// An exact distinct version is compiler input; this draft does not select a
/// persistent product or grant runtime invocation authority.
#[allow(
    clippy::result_large_err,
    reason = "retain the original module error without another allocation"
)]
pub(crate) fn emit_term_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
    version: AbiVersion,
) -> Result<TermEntryAdapterDraft, TermEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let signature = &declaration.signature;
    if version != AbiVersion::new(3, 0)
        || object.target_config().pointer_type() != I64
        || signature.call_conv != CallConv::SystemV
        || signature.params
            != [
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I64),
                AbiParam::new(I32),
            ]
        || signature.returns != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(TermEntryAdapterError::UnsupportedSignature);
    }
    let geometry = term_prefix_geometry();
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
    let mut valid = check_header(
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
        let next = check_header(&mut builder, address, kind, version, layout);
        valid = builder.ins().band(valid, next);
    }
    builder.ins().brif(valid, load, &[], refused, &[]);
    builder.switch_to_block(load);
    let operation =
        builder
            .ins()
            .load(I64, MemFlagsData::new(), runtime, geometry.operation as i32);
    let interrupt =
        builder
            .ins()
            .load(I64, MemFlagsData::new(), runtime, geometry.interrupt as i32);
    let packet = builder
        .ins()
        .load(I64, MemFlagsData::new(), code, geometry.packet as i32);
    let lender = builder
        .ins()
        .load(I64, MemFlagsData::new(), frame, geometry.lender as i32);
    let ordinal = builder.ins().load(
        I32,
        MemFlagsData::new(),
        frame,
        geometry.source_ordinal as i32,
    );
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, operation, 0);
    for address in [interrupt, packet, lender] {
        let next = builder.ins().icmp_imm(IntCC::NotEqual, address, 0);
        present = builder.ins().band(present, next);
    }
    builder.ins().brif(present, call, &[], refused, &[]);
    builder.switch_to_block(call);
    let body_call = builder
        .ins()
        .call(body_ref, &[runtime, code, frame, operation, ordinal]);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, 7);
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(TermEntryAdapterDraft {
        context,
        function,
        body_call,
    })
}

// All header coordinates originate in the single owning ABI types.
fn check_header(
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
