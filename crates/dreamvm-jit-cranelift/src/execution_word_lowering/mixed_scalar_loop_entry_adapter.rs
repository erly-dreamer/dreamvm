//! Physical contexts for the fresh mixed scalar and canonical CallExt product.
//!
//! Generated code carries only scalar shadows and opaque context handles. The
//! interpreter lender remains the sole owner of terms, registers, and dispatch.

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
use dreamvm_interp::{
    LatencyPolicy, NATIVE_SLOT_STEP_CAP, NativeMixedScalarLoopExit,
    NativeMixedScalarLoopInvocationScope,
};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::MixedScalarLoopPlan;

/// Synchronous canonical source/exit bridge. `mode` selects entry, a
/// canonical source operation, or an exact before-instruction exit.
pub(crate) type MixedScalarLoopSiteHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan> extern "C" fn(
        *mut MixedScalarLoopRuntimePrefix<'outer>,
        *const MixedScalarLoopCodePrefix<'plan>,
        *mut MixedScalarLoopFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
        u32,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct MixedScalarLoopRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) site: MixedScalarLoopSiteHelper,
    pub(crate) code_epoch: &'epoch AtomicU64,
}

#[repr(C)]
pub(crate) struct MixedScalarLoopCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) packet: &'plan MixedScalarLoopPlan,
    pub(crate) observed_epoch: u64,
}

#[repr(C)]
pub(crate) struct MixedScalarLoopFramePrefix<
    'outer,
    'services,
    'scope,
    'loan,
    'heap,
    'dispatch,
    'plan,
> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'outer mut NativeMixedScalarLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        LatencyPolicy,
    >,
    pub(crate) source_ordinal: u32,
    pub(crate) paid_debit: u32,
    pub(crate) paid_present: u32,
    pub(crate) slot_steps: u32,
    pub(crate) fcalls: i32,
    pub(crate) young_pressure: u32,
    /// Dispatcher preemption gate, captured from the original invocation.
    pub(crate) yield_enabled: u32,
    pub(crate) base_y_top: u64,
    pub(crate) base_stack_words: u64,
    /// Valid Small shadows for X0, X1, Y0, and Y1 respectively.
    pub(crate) small_mask: u32,
    pub(crate) reserved_mask: u32,
    pub(crate) small_x0: i64,
    pub(crate) small_x1: i64,
    pub(crate) small_y0: i64,
    pub(crate) small_y1: i64,
}

type ConcreteFrame =
    MixedScalarLoopFramePrefix<'static, 'static, 'static, 'static, 'static, 'static, 'static>;

pub(crate) struct MixedScalarLoopPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) site: usize,
    pub(crate) code_epoch: usize,
    pub(crate) packet: usize,
    pub(crate) observed_epoch: usize,
    pub(crate) lender: usize,
    pub(crate) source_ordinal: usize,
    pub(crate) paid_debit: usize,
    pub(crate) paid_present: usize,
    pub(crate) slot_steps: usize,
    pub(crate) fcalls: usize,
    pub(crate) young_pressure: usize,
    pub(crate) yield_enabled: usize,
    pub(crate) base_y_top: usize,
    pub(crate) base_stack_words: usize,
    pub(crate) small_mask: usize,
    pub(crate) small_x0: usize,
    pub(crate) small_x1: usize,
    pub(crate) small_y0: usize,
    pub(crate) small_y1: usize,
}

pub(crate) fn mixed_scalar_loop_prefix_geometry() -> MixedScalarLoopPrefixGeometry {
    MixedScalarLoopPrefixGeometry {
        runtime: AbiLayout::of::<MixedScalarLoopRuntimePrefix<'static>>(),
        code: AbiLayout::of::<MixedScalarLoopCodePrefix<'static>>(),
        frame: AbiLayout::of::<ConcreteFrame>(),
        site: offset_of!(MixedScalarLoopRuntimePrefix<'static>, site),
        code_epoch: offset_of!(MixedScalarLoopRuntimePrefix<'static>, code_epoch),
        packet: offset_of!(MixedScalarLoopCodePrefix<'static>, packet),
        observed_epoch: offset_of!(MixedScalarLoopCodePrefix<'static>, observed_epoch),
        lender: offset_of!(ConcreteFrame, lender),
        source_ordinal: offset_of!(ConcreteFrame, source_ordinal),
        paid_debit: offset_of!(ConcreteFrame, paid_debit),
        paid_present: offset_of!(ConcreteFrame, paid_present),
        slot_steps: offset_of!(ConcreteFrame, slot_steps),
        fcalls: offset_of!(ConcreteFrame, fcalls),
        young_pressure: offset_of!(ConcreteFrame, young_pressure),
        yield_enabled: offset_of!(ConcreteFrame, yield_enabled),
        base_y_top: offset_of!(ConcreteFrame, base_y_top),
        base_stack_words: offset_of!(ConcreteFrame, base_stack_words),
        small_mask: offset_of!(ConcreteFrame, small_mask),
        small_x0: offset_of!(ConcreteFrame, small_x0),
        small_x1: offset_of!(ConcreteFrame, small_x1),
        small_y0: offset_of!(ConcreteFrame, small_y0),
        small_y1: offset_of!(ConcreteFrame, small_y1),
    }
}

pub(crate) const MIXED_MODE_ENTRY: u32 = 0;
pub(crate) const MIXED_MODE_CANONICAL_SOURCE: u32 = 1;
pub(crate) const MIXED_MODE_BEFORE_INSTRUCTION_EXIT: u32 = 2;
pub(crate) const MIXED_MODE_CALL_EXT: u32 = 3;

pub(crate) const MIXED_STATUS_CONTINUE: u32 = 0;
pub(crate) const MIXED_STATUS_PENDING: u32 = 1;
pub(crate) const MIXED_STATUS_TERMINAL: u32 = 2;
pub(crate) const MIXED_STATUS_PROTOCOL_FAILURE: u32 = 3;
pub(crate) const MIXED_STATUS_DEOPT: u32 = 4;
pub(crate) const MIXED_STATUS_BUDGET: u32 = 5;
pub(crate) const MIXED_STATUS_EPOCH: u32 = 6;
pub(crate) const MIXED_STATUS_REFUSED: u32 = 7;
pub(crate) const MIXED_STATUS_AFTER_EFFECT: u32 = 8;

pub(crate) const MIXED_EXIT_DEOPT: u32 = 0;
pub(crate) const MIXED_EXIT_BUDGET: u32 = 1;
pub(crate) const MIXED_EXIT_EPOCH: u32 = 2;

const _: () = assert!(MIXED_EXIT_DEOPT == NativeMixedScalarLoopExit::Deopt as u32);
const _: () = assert!(MIXED_EXIT_BUDGET == NativeMixedScalarLoopExit::Budget as u32);
const _: () = assert!(MIXED_EXIT_EPOCH == NativeMixedScalarLoopExit::Epoch as u32);

pub(crate) fn mixed_scalar_loop_provider_requirements()
-> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};
    let geometry = mixed_scalar_loop_prefix_geometry();
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 3),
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

pub(crate) fn mixed_scalar_loop_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.mixed-scalar-canonical-callext.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
    let geometry = mixed_scalar_loop_prefix_geometry();
    let requirements = mixed_scalar_loop_provider_requirements();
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
        geometry.site,
        geometry.code_epoch,
        geometry.packet,
        geometry.observed_epoch,
        geometry.lender,
        geometry.source_ordinal,
        geometry.paid_debit,
        geometry.paid_present,
        geometry.slot_steps,
        geometry.fcalls,
        geometry.young_pressure,
        geometry.yield_enabled,
        geometry.base_y_top,
        geometry.base_stack_words,
        geometry.small_mask,
        geometry.small_x0,
        geometry.small_x1,
        geometry.small_y0,
        geometry.small_y1,
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    for value in [
        1u64, // ABI protocol version
        3,    // entry/body pointer parameters
        3,    // callback context pointers
        2,    // callback scalar parameters
        4,    // CallExt thunk parameters
        64,   // context and scalar pointer widths
        32,   // status, ordinal, debit, step and mask widths
        4,    // scalar shadow count
        MIXED_MODE_ENTRY as u64,
        MIXED_MODE_CANONICAL_SOURCE as u64,
        MIXED_MODE_BEFORE_INSTRUCTION_EXIT as u64,
        MIXED_MODE_CALL_EXT as u64,
        MIXED_STATUS_CONTINUE as u64,
        MIXED_STATUS_PENDING as u64,
        MIXED_STATUS_TERMINAL as u64,
        MIXED_STATUS_PROTOCOL_FAILURE as u64,
        MIXED_STATUS_DEOPT as u64,
        MIXED_STATUS_BUDGET as u64,
        MIXED_STATUS_EPOCH as u64,
        MIXED_STATUS_REFUSED as u64,
        MIXED_STATUS_AFTER_EFFECT as u64,
        MIXED_EXIT_DEOPT as u64,
        MIXED_EXIT_BUDGET as u64,
        MIXED_EXIT_EPOCH as u64,
        NATIVE_SLOT_STEP_CAP as u64,
    ] {
        digest.update(value.to_le_bytes());
    }
    for protocol in [
        b"body:entry-once,source-debit-step-poll-in-SSA,canonical-operation-boundary,exact-exit"
            .as_slice(),
        b"small-shadows:X0,X1,Y0,Y1;no-term-word-or-register-pointer-crosses-ABI".as_slice(),
        b"site-helper:entry,canonical-source,before-instruction-exit,call-ext".as_slice(),
        b"call-ext-thunk:one-canonical-dispatch-per-dynamic-site".as_slice(),
        b"dispatcher-slot-steps:seed-original,publish-on-operation-or-exit".as_slice(),
        b"poll:yield-enabled-gates-latency-step-cap-and-thread-local-pressure".as_slice(),
        b"signals:ordinary-dispatcher-drains-on-the-existing-yield-path".as_slice(),
    ] {
        digest.update((protocol.len() as u64).to_le_bytes());
        digest.update(protocol);
    }
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

pub(crate) struct MixedScalarLoopEntryAdapterDraft {
    pub(crate) context: Context,
    pub(crate) function: FuncId,
    pub(crate) body_call: Inst,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum MixedScalarLoopEntryAdapterError {
    #[error("mixed scalar entry requires its closed SystemV ABI 3.3 body")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

#[allow(
    clippy::result_large_err,
    reason = "preserve the original object-module error"
)]
pub(crate) fn emit_mixed_scalar_loop_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
) -> Result<MixedScalarLoopEntryAdapterDraft, MixedScalarLoopEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let signature = &declaration.signature;
    if object.target_config().pointer_type() != I64
        || signature.call_conv != CallConv::SystemV
        || signature.params.as_slice() != [AbiParam::new(I64); 3]
        || signature.returns.as_slice() != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(MixedScalarLoopEntryAdapterError::UnsupportedSignature);
    }
    let geometry = mixed_scalar_loop_prefix_geometry();
    let version = AbiVersion::new(3, 3);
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
    let fields = builder.create_block();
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
        let field = check_header(&mut builder, address, kind, version, layout);
        valid = builder.ins().band(valid, field);
    }
    builder.ins().brif(valid, fields, &[], refused, &[]);
    builder.switch_to_block(fields);
    let site = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, geometry.site as i32);
    let epoch = builder.ins().load(
        I64,
        MemFlagsData::new(),
        runtime,
        geometry.code_epoch as i32,
    );
    let packet = builder
        .ins()
        .load(I64, MemFlagsData::new(), code, geometry.packet as i32);
    let observed_epoch = builder.ins().load(
        I64,
        MemFlagsData::new(),
        code,
        geometry.observed_epoch as i32,
    );
    let lender = builder
        .ins()
        .load(I64, MemFlagsData::new(), frame, geometry.lender as i32);
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, site, 0);
    // `observed_epoch` is an integer generation and may validly be zero.
    for address in [epoch, packet, lender] {
        let next = builder.ins().icmp_imm(IntCC::NotEqual, address, 0);
        present = builder.ins().band(present, next);
    }
    builder.ins().brif(present, call, &[], refused, &[]);
    builder.switch_to_block(call);
    let body_call = builder.ins().call(body_ref, &[runtime, code, frame]);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, i64::from(MIXED_STATUS_REFUSED));
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(MixedScalarLoopEntryAdapterDraft {
        context,
        function,
        body_call,
    })
}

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
