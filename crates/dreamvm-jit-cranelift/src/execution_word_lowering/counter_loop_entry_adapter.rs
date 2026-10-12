//! Private ABI prefixes and the checked entry into the scoped counter loop.
//!
//! The canonical process retains every BEAM term. These prefixes expose only
//! the original typed lender, immutable source commitments, interruption
//! atomics, and invocation-local scalar receipt fields.

use core::mem::{offset_of, size_of};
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
    LatencyPolicy, NativeCounterLoopBoundaryMode, NativeCounterLoopInvocationScope,
};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::CounterLoopPlan;

pub(crate) const COUNTER_STATUS_CONTINUE: u32 = 0;
pub(crate) const COUNTER_STATUS_PENDING: u32 = 1;
pub(crate) const COUNTER_STATUS_TERMINAL: u32 = 2;
pub(crate) const COUNTER_STATUS_PROTOCOL_FAILURE: u32 = 3;
pub(crate) const COUNTER_STATUS_BEFORE_INSTRUCTION_DEOPT: u32 = 4;
pub(crate) const COUNTER_STATUS_BUDGET: u32 = 5;
pub(crate) const COUNTER_STATUS_CODE_EPOCH: u32 = 6;
pub(crate) const COUNTER_STATUS_REFUSED: u32 = 7;
pub(crate) const COUNTER_STATUS_AFTER_EFFECT_HANDOFF: u32 = 8;
pub(crate) const COUNTER_STATUS_TRACE_GENERATION: u32 = 9;

pub(crate) const COUNTER_BOUNDARY_ENTRY_ALLOCATE: u32 = 0;
pub(crate) const COUNTER_BOUNDARY_STOP_BEFORE_SOURCE: u32 = 1;
pub(crate) const COUNTER_BOUNDARY_CANONICAL_BASE: u32 = 2;

/// The original lender receives one callback for each executed `CallExt`.
pub(crate) type CounterCallExtHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan> extern "C" fn(
        *mut CounterRuntimePrefix<'outer>,
        *const CounterCodePrefix<'plan>,
        *mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
        u32,
    ) -> u32;

/// The lender consumes only the initial allocation, exact stops, and base
/// return escape. Scalar source work stays in generated code.
pub(crate) type CounterLoopBoundaryHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan> extern "C" fn(
        *mut CounterRuntimePrefix<'outer>,
        *const CounterCodePrefix<'plan>,
        *mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
        u32,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct CounterRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) call_ext: CounterCallExtHelper,
    pub(crate) boundary: CounterLoopBoundaryHelper,
    pub(crate) code_epoch: &'epoch AtomicU64,
    pub(crate) selected_trace_generation: &'epoch AtomicU64,
}

#[repr(C)]
pub(crate) struct CounterCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) packet: &'plan CounterLoopPlan,
    pub(crate) observed_code_epoch: u64,
    pub(crate) captured_trace_generation: u64,
}

#[repr(C)]
pub(crate) struct CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'outer mut NativeCounterLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        LatencyPolicy,
    >,
    /// Current source coordinate used by the original lender on every exit.
    pub(crate) source_ordinal: u32,
    /// Canonical Small count represented as an integer while native code runs.
    pub(crate) small_counter: i64,
    /// Remaining original process reductions, without a second budget owner.
    pub(crate) fcalls: i32,
    /// Invocation-local source steps used by the original slot cap.
    pub(crate) steps: u32,
    /// Sticky young allocation pressure refreshed by canonical callbacks.
    pub(crate) young_pressure: u32,
}

type ConcreteFrame =
    CounterFramePrefix<'static, 'static, 'static, 'static, 'static, 'static, 'static>;

/// Actual prefix geometry consumed by the entry and body emitters.
#[derive(Clone, Copy)]
pub(crate) struct CounterLoopPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) call_ext: usize,
    pub(crate) boundary: usize,
    pub(crate) code_epoch: usize,
    pub(crate) selected_trace_generation: usize,
    pub(crate) packet: usize,
    pub(crate) observed_code_epoch: usize,
    pub(crate) captured_trace_generation: usize,
    pub(crate) lender: usize,
    pub(crate) source_ordinal: usize,
    pub(crate) small_counter: usize,
    pub(crate) fcalls: usize,
    pub(crate) steps: usize,
    pub(crate) young_pressure: usize,
}

pub(crate) fn counter_loop_prefix_geometry() -> CounterLoopPrefixGeometry {
    CounterLoopPrefixGeometry {
        runtime: AbiLayout::of::<CounterRuntimePrefix<'static>>(),
        code: AbiLayout::of::<CounterCodePrefix<'static>>(),
        frame: AbiLayout::of::<ConcreteFrame>(),
        call_ext: offset_of!(CounterRuntimePrefix<'static>, call_ext),
        boundary: offset_of!(CounterRuntimePrefix<'static>, boundary),
        code_epoch: offset_of!(CounterRuntimePrefix<'static>, code_epoch),
        selected_trace_generation: offset_of!(
            CounterRuntimePrefix<'static>,
            selected_trace_generation
        ),
        packet: offset_of!(CounterCodePrefix<'static>, packet),
        observed_code_epoch: offset_of!(CounterCodePrefix<'static>, observed_code_epoch),
        captured_trace_generation: offset_of!(
            CounterCodePrefix<'static>,
            captured_trace_generation
        ),
        lender: offset_of!(ConcreteFrame, lender),
        source_ordinal: offset_of!(ConcreteFrame, source_ordinal),
        small_counter: offset_of!(ConcreteFrame, small_counter),
        fcalls: offset_of!(ConcreteFrame, fcalls),
        steps: offset_of!(ConcreteFrame, steps),
        young_pressure: offset_of!(ConcreteFrame, young_pressure),
    }
}

/// Required ABI prefixes for the distinct private 3.2 counter-loop product.
pub(crate) fn counter_loop_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};

    let geometry = counter_loop_prefix_geometry();
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 2),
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

/// Fingerprint the actual 3.2 context geometry and the scalar-only protocol.
pub(crate) fn counter_loop_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};

    let geometry = counter_loop_prefix_geometry();
    let requirements = counter_loop_provider_requirements();
    let mut digest = Sha256::new();
    digest.update(b"DREAM.scoped-counter-loop.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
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
        geometry.call_ext,
        geometry.boundary,
        geometry.code_epoch,
        geometry.selected_trace_generation,
        geometry.packet,
        geometry.observed_code_epoch,
        geometry.captured_trace_generation,
        geometry.lender,
        geometry.source_ordinal,
        geometry.small_counter,
        geometry.fcalls,
        geometry.steps,
        geometry.young_pressure,
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    // SystemV x86-64: entry/body have three context pointers and return u32.
    // The two helpers add one or two u32 coordinates and return a u32 status.
    for value in [
        1u64, 3, 3, 4, 5, 64, 32, 8, 500_000,
        1, // concrete LatencyPolicy with call-boundary yield
    ] {
        digest.update(value.to_le_bytes());
    }
    for protocol in [
        b"entry/body:continue,pending,terminal,protocol,deopt,budget,epoch,refused,handoff,trace".as_slice(),
        b"call_ext:runtime,code,frame,source_ordinal:u32->status:u32".as_slice(),
        b"boundary:runtime,code,frame,source_ordinal:u32,mode:u32->status:u32".as_slice(),
        b"boundary-mode:entry-allocate,stop-before-source,canonical-base".as_slice(),
        b"frame-scalars:source-ordinal:u32,small-counter:i64,fcalls:i32,steps:u32,young-pressure:u32".as_slice(),
    ] {
        digest.update((protocol.len() as u64).to_le_bytes());
        digest.update(protocol);
    }
    for status in [
        COUNTER_STATUS_CONTINUE,
        COUNTER_STATUS_PENDING,
        COUNTER_STATUS_TERMINAL,
        COUNTER_STATUS_PROTOCOL_FAILURE,
        COUNTER_STATUS_BEFORE_INSTRUCTION_DEOPT,
        COUNTER_STATUS_BUDGET,
        COUNTER_STATUS_CODE_EPOCH,
        COUNTER_STATUS_REFUSED,
        COUNTER_STATUS_AFTER_EFFECT_HANDOFF,
        COUNTER_STATUS_TRACE_GENERATION,
        COUNTER_BOUNDARY_ENTRY_ALLOCATE,
        COUNTER_BOUNDARY_STOP_BEFORE_SOURCE,
        COUNTER_BOUNDARY_CANONICAL_BASE,
    ] {
        digest.update(status.to_le_bytes());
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
    #[error("counter-loop entry requires a closed SystemV body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

/// Emit an actual three-context entry with exact 3.2 prefix checks.
#[allow(
    clippy::result_large_err,
    reason = "retain the original module error inline without allocating a new error owner"
)]
pub(crate) fn emit_counter_loop_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
    version: AbiVersion,
) -> Result<CounterLoopEntryAdapterDraft, CounterLoopEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let signature = &declaration.signature;
    if version != AbiVersion::new(3, 2)
        || object.target_config().pointer_type() != I64
        || signature.call_conv != CallConv::SystemV
        || signature.params != [AbiParam::new(I64); 3]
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
    let mut valid = check_counter_header(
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
        let next = check_counter_header(&mut builder, address, kind, version, layout);
        valid = builder.ins().band(valid, next);
    }
    builder.ins().brif(valid, fields, &[], refused, &[]);

    builder.switch_to_block(fields);
    let mut pointer_fields = [
        (runtime, geometry.call_ext),
        (runtime, geometry.boundary),
        (runtime, geometry.code_epoch),
        (runtime, geometry.selected_trace_generation),
        (code, geometry.packet),
        (frame, geometry.lender),
    ]
    .into_iter();
    let (address, offset) = pointer_fields.next().expect("fixed pointer field set");
    let pointer = builder
        .ins()
        .load(I64, MemFlagsData::new(), address, offset as i32);
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, pointer, 0);
    for (address, offset) in pointer_fields {
        let pointer = builder
            .ins()
            .load(I64, MemFlagsData::new(), address, offset as i32);
        let non_null = builder.ins().icmp_imm(IntCC::NotEqual, pointer, 0);
        present = builder.ins().band(present, non_null);
    }
    builder.ins().brif(present, call, &[], refused, &[]);

    builder.switch_to_block(call);
    let body_call = builder.ins().call(body_ref, &[runtime, code, frame]);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);

    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, i64::from(COUNTER_STATUS_REFUSED));
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(CounterLoopEntryAdapterDraft {
        context,
        function,
        body_call,
    })
}

fn check_counter_header(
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
    let actual_kind = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        AbiHeader::kind_offset() as i32,
    );
    let kind_valid = builder
        .ins()
        .icmp_imm(IntCC::Equal, actual_kind, i64::from(kind.get()));
    valid = builder.ins().band(valid, kind_valid);
    let major = builder.ins().load(
        I16,
        MemFlagsData::new(),
        address,
        (AbiHeader::version_offset() + AbiVersion::major_offset()) as i32,
    );
    let major_valid = builder
        .ins()
        .icmp_imm(IntCC::Equal, major, i64::from(version.major()));
    valid = builder.ins().band(valid, major_valid);
    let minor = builder.ins().load(
        I16,
        MemFlagsData::new(),
        address,
        (AbiHeader::version_offset() + AbiVersion::minor_offset()) as i32,
    );
    let minor_valid = builder
        .ins()
        .icmp_imm(IntCC::Equal, minor, i64::from(version.minor()));
    valid = builder.ins().band(valid, minor_valid);
    let size = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        (AbiHeader::layout_offset() + AbiLayout::size_offset()) as i32,
    );
    let size_valid = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        size,
        i64::from(layout.size()),
    );
    valid = builder.ins().band(valid, size_valid);
    let align = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        (AbiHeader::layout_offset() + AbiLayout::align_offset()) as i32,
    );
    let align_valid = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        align,
        i64::from(layout.align()),
    );
    let previous = builder.ins().iadd_imm(align, -1);
    let excess_bits = builder.ins().band(align, previous);
    let power_of_two = builder.ins().icmp_imm(IntCC::Equal, excess_bits, 0);
    let align_valid = builder.ins().band(align_valid, power_of_two);
    builder.ins().band(valid, align_valid)
}

const _: () = {
    assert!(size_of::<CounterRuntimePrefix<'static>>() > size_of::<AbiHeader>());
    assert!(size_of::<CounterCodePrefix<'static>>() > size_of::<AbiHeader>());
    assert!(size_of::<ConcreteFrame>() > size_of::<AbiHeader>());
    assert!(NativeCounterLoopBoundaryMode::EntryAllocate as u32 == COUNTER_BOUNDARY_ENTRY_ALLOCATE);
    assert!(
        NativeCounterLoopBoundaryMode::StopBeforeSource as u32
            == COUNTER_BOUNDARY_STOP_BEFORE_SOURCE
    );
    assert!(NativeCounterLoopBoundaryMode::CanonicalBase as u32 == COUNTER_BOUNDARY_CANONICAL_BASE);
};
