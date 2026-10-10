//! Actual three-context entry into the private integer body.
//!
//! These private physical prefixes remain unpublished compiler input. They do
//! not select a persistent product, grant a binding, or permit invocation.

use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicU64;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{AbiParam, Inst, InstBuilder, MemFlagsData, Value};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind};

#[repr(C)]
struct RuntimePrefix {
    header: AbiHeader,
    interrupt: *const AtomicU64,
}

#[repr(C)]
struct CodePrefix {
    header: AbiHeader,
}

#[repr(C)]
struct FramePrefix {
    header: AbiHeader,
    x: *mut u64,
    y: *mut u64,
    parents: *mut u64,
    parent_capacity: u64,
    metadata: *mut [u64; 4],
    reductions: u64,
    observed_interrupt: u64,
    resume: u64,
    parent_count: u64,
}

/// A real entry definition and its actual call into a closed local body.
pub(super) struct IntegerEntryAdapterDraft {
    pub(super) context: Context,
    pub(super) function: FuncId,
    pub(super) body_call: Inst,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum IntegerEntryAdapterError {
    #[error("integer entry requires a closed local body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

/// Emit and declare the actual public-shape entry in the body's own object.
///
/// All prefixes are checked before loading their body inputs. The closed local
/// call retains the private ten-argument signature rather than treating it as
/// the entry ABI. Bad prefixes refuse without publishing a reconstructed state.
pub(super) fn emit_integer_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
) -> Result<IntegerEntryAdapterDraft, IntegerEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let target = &declaration.signature;
    if object.target_config().pointer_type() != I64
        || target.params != [AbiParam::new(I64); 10]
        || target.returns != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(IntegerEntryAdapterError::UnsupportedSignature);
    }
    let mut context = object.make_context();
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));
    let function = object.declare_function(name, Linkage::Export, &context.func.signature)?;
    let body_ref = object.declare_func_in_func(body, &mut context.func);
    let mut builder_context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
    let entry = builder.create_block();
    let headers = builder.create_block();
    let call = builder.create_block();
    let refused = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry).to_vec();
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];
    let runtime_present = builder.ins().icmp_imm(IntCC::NotEqual, runtime, 0);
    let code_present = builder.ins().icmp_imm(IntCC::NotEqual, code, 0);
    let frame_present = builder.ins().icmp_imm(IntCC::NotEqual, frame, 0);
    let contexts_present = builder.ins().band(runtime_present, code_present);
    let contexts_present = builder.ins().band(contexts_present, frame_present);
    builder
        .ins()
        .brif(contexts_present, headers, &[], refused, &[]);

    builder.switch_to_block(headers);
    let runtime_valid = check_header::<RuntimePrefix>(&mut builder, runtime, AbiKind::RUNTIME_CTX);
    let code_valid = check_header::<CodePrefix>(&mut builder, code, AbiKind::CODE_CTX);
    let frame_valid = check_header::<FramePrefix>(&mut builder, frame, AbiKind::NATIVE_FRAME);
    let valid = builder.ins().band(runtime_valid, code_valid);
    let valid = builder.ins().band(valid, frame_valid);
    builder.ins().brif(valid, call, &[], refused, &[]);

    builder.switch_to_block(call);
    let fields = [
        offset_of!(FramePrefix, x),
        offset_of!(FramePrefix, y),
        offset_of!(FramePrefix, parents),
        offset_of!(FramePrefix, parent_capacity),
        offset_of!(FramePrefix, metadata),
        offset_of!(FramePrefix, reductions),
        offset_of!(FramePrefix, observed_interrupt),
    ];
    let mut arguments = Vec::with_capacity(10);
    for offset in fields {
        arguments.push(
            builder
                .ins()
                .load(I64, MemFlagsData::new(), frame, offset as i32),
        );
    }
    arguments.push(builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        offset_of!(RuntimePrefix, interrupt) as i32,
    ));
    arguments.push(builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        offset_of!(FramePrefix, resume) as i32,
    ));
    arguments.push(builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        offset_of!(FramePrefix, parent_count) as i32,
    ));
    let body_call = builder.ins().call(body_ref, &arguments);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);

    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, 4);
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(IntegerEntryAdapterDraft {
        context,
        function,
        body_call,
    })
}

fn check_header<T>(builder: &mut FunctionBuilder<'_>, address: Value, kind: AbiKind) -> Value {
    let magic = builder.ins().load(I64, MemFlagsData::new(), address, 0);
    let magic = builder
        .ins()
        .icmp_imm(IntCC::Equal, magic, u64::from_le_bytes(ABI_MAGIC) as i64);
    let actual_kind = builder.ins().load(I32, MemFlagsData::new(), address, 8);
    let kind = builder
        .ins()
        .icmp_imm(IntCC::Equal, actual_kind, i64::from(kind.get()));
    let major = builder.ins().load(
        cranelift_codegen::ir::types::I16,
        MemFlagsData::new(),
        address,
        12,
    );
    let version = builder.ins().icmp_imm(IntCC::Equal, major, 2);
    let size = builder.ins().load(I32, MemFlagsData::new(), address, 16);
    let size = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        size,
        size_of::<T>() as i64,
    );
    let provided_align = builder.ins().load(I32, MemFlagsData::new(), address, 20);
    let align = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        provided_align,
        core::mem::align_of::<T>() as i64,
    );
    // Match AbiHeader's prefix rule: a larger declared alignment must still
    // be a power of two. The minimum-alignment check already excludes zero.
    let previous = builder.ins().iadd_imm(provided_align, -1);
    let excess_bits = builder.ins().band(provided_align, previous);
    let power_of_two = builder.ins().icmp_imm(IntCC::Equal, excess_bits, 0);
    let align = builder.ins().band(align, power_of_two);
    let valid = builder.ins().band(magic, kind);
    let valid = builder.ins().band(valid, version);
    let valid = builder.ins().band(valid, size);
    builder.ins().band(valid, align)
}
