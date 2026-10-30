//! Actual three-context entry into the private integer body.
//!
//! The physical prefixes are private ABI inputs. Their fields do not create a
//! binding or invocation authority; the interpreter lends each generated call
//! its exact reader-scoped forwarding target.

use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicBool;
use core::sync::atomic::AtomicU64;
use dreamvm_interp::NativeArgumentForwardingBinding;
#[cfg(feature = "execution-word-jit")]
use dreamvm_native_statepoint::NativeIntegerParentWord;
use dreamvm_native_statepoint::{INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS};
#[cfg(feature = "execution-word-jit")]
use dreamvm_term::ExecutionWord;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{AbiParam, Inst, InstBuilder, MemFlagsData, Value};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};

#[cfg(not(feature = "scalar-bs-match-helper-jit"))]
pub(crate) const INTEGER_EXECUTION_PRODUCT: dreamvm_native_code::NativeExecutionProduct =
    dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21;
#[cfg(feature = "scalar-bs-match-helper-jit")]
pub(crate) const INTEGER_EXECUTION_PRODUCT: dreamvm_native_code::NativeExecutionProduct =
    dreamvm_native_code::NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22;
pub(crate) const INTEGER_BODY_ARGUMENTS: usize = 13;

#[repr(C)]
pub(crate) struct RuntimePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) interrupt: *const AtomicU64,
}

#[repr(C)]
pub(crate) struct CodePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) target: *const MachineChildTarget<'static>,
    pub(crate) forwarding_target: *const ArgumentForwardingTarget<'static>,
    #[cfg(feature = "scalar-bs-match-helper-jit")]
    pub(crate) scalar_binary_target: *const ScalarBinaryTarget,
}

/// Invocation-local callback and disjoint result scratch for the scalar cut.
#[cfg(feature = "scalar-bs-match-helper-jit")]
#[repr(C)]
pub(crate) struct ScalarBinaryTarget {
    pub(crate) callback: *const (),
    pub(crate) context: *const (),
    pub(crate) scratch: *mut u64,
}

/// Private source-bound data read by one qualified generated body.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ArgumentForwardingTarget<'reader> {
    pub(crate) valid: u64,
    pub(crate) source: u64,
    pub(crate) successor: u64,
    pub(crate) arguments: [u64; 2],
    pub(crate) ordinal: u64,
    pub(crate) debit: u64,
    pub(crate) callable_epoch: u64,
    pub(crate) trace_generation: *const AtomicU64,
    pub(crate) expected_trace_generation: u64,
    pub(crate) debugger_attached: *const AtomicBool,
    _reader: core::marker::PhantomData<&'reader NativeArgumentForwardingBinding<'reader>>,
}

impl<'reader> ArgumentForwardingTarget<'reader> {
    pub(crate) fn from_binding(binding: NativeArgumentForwardingBinding<'reader>) -> Self {
        Self {
            valid: 1,
            source: binding.source(),
            successor: binding.successor(),
            arguments: binding.arguments(),
            ordinal: binding.ordinal(),
            debit: binding.debit(),
            callable_epoch: binding.callable_epoch(),
            trace_generation: binding.trace_generation_ptr(),
            expected_trace_generation: binding.expected_trace_generation(),
            debugger_attached: binding.debugger_attached_ptr(),
            _reader: core::marker::PhantomData,
        }
    }
}

#[repr(C)]
pub(crate) struct FramePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) x: *mut u64,
    pub(crate) y: *mut u64,
    pub(crate) parents: *mut u64,
    pub(crate) parent_capacity: u64,
    pub(crate) metadata: *mut [u64; 4],
    pub(crate) reductions: u64,
    pub(crate) observed_interrupt: u64,
    pub(crate) resume: u64,
    pub(crate) parent_count: u64,
    pub(crate) child: *mut FramePrefix,
    pub(crate) receipt: *mut MachineChildReceipt,
}

#[repr(C)]
pub(crate) struct MachineChildTarget<'borrow> {
    pub(crate) body: *const u8,
    pub(crate) code: *const CodePrefix,
    pub(crate) view: usize,
    pub(crate) epoch: u64,
    pub(crate) source: u64,
    pub(crate) successor: u64,
    pub(crate) debit: u64,
    pub(crate) kind: u64,
    borrowed: core::marker::PhantomData<(&'borrow [u8], &'borrow CodePrefix)>,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct MachineChildReceipt {
    pub(crate) entered: u64,
    pub(crate) view: usize,
    pub(crate) status: u64,
}
struct MachineChildInputs<'borrow> {
    target: &'borrow MachineChildTarget<'borrow>,
    frame: &'borrow mut FramePrefix,
    receipt: &'borrow mut MachineChildReceipt,
}
impl<'borrow> MachineChildTarget<'borrow> {
    #[cfg(feature = "execution-word-jit")]
    pub(crate) fn new(
        body: crate::safe_artifact_loader::QualifiedIntegerBody<'borrow>,
        code: &'borrow CodePrefix,
        view: usize,
        epoch: u64,
        source: u64,
        successor: u64,
        debit: u32,
    ) -> Option<Self> {
        if view == 0 || source == 0 || successor == 0 || debit == 0 || !code.target.is_null() {
            return None;
        }
        if !code.forwarding_target.is_null() {
            return None;
        }
        Some(Self {
            body: body.as_ptr(),
            code,
            view,
            epoch,
            source,
            successor,
            debit: u64::from(debit),
            kind: 1,
            borrowed: core::marker::PhantomData,
        })
    }
}

/// A real entry definition and its actual call into a closed local body.
pub(crate) struct IntegerEntryAdapterDraft {
    pub(crate) context: Context,
    pub(crate) function: FuncId,
    pub(crate) body_call: Inst,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum IntegerEntryAdapterError {
    #[error("integer entry requires a closed local body on the selected target")]
    UnsupportedSignature,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

/// Emit and declare the actual public-shape entry in the body's own object.
///
/// All prefixes are checked before loading their body inputs. The closed local
/// call passes ten scalar arguments and three context pointers. Bad prefixes
/// refuse without publishing a reconstructed state.
#[allow(
    clippy::result_large_err,
    reason = "retain the original module error inline without allocating a new error owner"
)]
pub(crate) fn emit_integer_entry_adapter(
    object: &mut ObjectModule,
    body: FuncId,
    name: &str,
) -> Result<IntegerEntryAdapterDraft, IntegerEntryAdapterError> {
    let declaration = object.declarations().get_function_decl(body);
    let target = &declaration.signature;
    if object.target_config().pointer_type() != I64
        || target.params != [AbiParam::new(I64); INTEGER_BODY_ARGUMENTS]
        || target.returns != [AbiParam::new(I32)]
        || declaration.linkage != Linkage::Local
        || object.isa().endianness() != cranelift_codegen::ir::Endianness::Little
    {
        return Err(IntegerEntryAdapterError::UnsupportedSignature);
    }
    let mut context = object.make_context();
    context.func.signature.call_conv = cranelift_codegen::isa::CallConv::SystemV;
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
    let mut arguments = Vec::with_capacity(INTEGER_BODY_ARGUMENTS);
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
    arguments.extend([runtime, code, frame]);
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
    let magic = builder.ins().load(
        I64,
        MemFlagsData::new(),
        address,
        AbiHeader::magic_offset() as i32,
    );
    let magic = builder
        .ins()
        .icmp_imm(IntCC::Equal, magic, u64::from_le_bytes(ABI_MAGIC) as i64);
    let actual_kind = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        AbiHeader::kind_offset() as i32,
    );
    let kind = builder
        .ins()
        .icmp_imm(IntCC::Equal, actual_kind, i64::from(kind.get()));
    let major = builder.ins().load(
        cranelift_codegen::ir::types::I16,
        MemFlagsData::new(),
        address,
        (AbiHeader::version_offset() + AbiVersion::major_offset()) as i32,
    );
    let selected_version = INTEGER_EXECUTION_PRODUCT.abi_version();
    let version = builder
        .ins()
        .icmp_imm(IntCC::Equal, major, i64::from(selected_version.major()));
    let version = {
        let minor = builder.ins().load(
            cranelift_codegen::ir::types::I16,
            MemFlagsData::new(),
            address,
            (AbiHeader::version_offset() + AbiVersion::minor_offset()) as i32,
        );
        let minor =
            builder
                .ins()
                .icmp_imm(IntCC::Equal, minor, i64::from(selected_version.minor()));
        builder.ins().band(version, minor)
    };
    let size = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        (AbiHeader::layout_offset() + AbiLayout::size_offset()) as i32,
    );
    let size = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        size,
        size_of::<T>() as i64,
    );
    let provided_align = builder.ins().load(
        I32,
        MemFlagsData::new(),
        address,
        (AbiHeader::layout_offset() + AbiLayout::align_offset()) as i32,
    );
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

/// Actual selected prefixes required by the generated integer entry.
pub(crate) fn integer_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiLayout, AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};
    let requirement = |kind, layout| AbiRequirement {
        kind,
        minimum_version: INTEGER_EXECUTION_PRODUCT.abi_version(),
        minimum_layout: layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(AbiKind::RUNTIME_CTX, AbiLayout::of::<RuntimePrefix>()),
        requirement(AbiKind::CODE_CTX, AbiLayout::of::<CodePrefix>()),
        requirement(AbiKind::NATIVE_FRAME, AbiLayout::of::<FramePrefix>()),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}
/// Canonical digest of the actual layouts, arguments, return and exit meanings.
pub(crate) fn integer_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.execution-word-integer.provider-layout.direct-child-body-v1\0");
    digest.update(b"canonical-arguments.scalar-bank-deopt.v1\0");
    #[cfg(feature = "scalar-bs-match-helper-jit")]
    {
        digest.update(b"scoped-scalar-binary-helper.v1\0");
        for value in [
            offset_of!(CodePrefix, scalar_binary_target),
            offset_of!(ScalarBinaryTarget, callback),
            offset_of!(ScalarBinaryTarget, context),
            offset_of!(ScalarBinaryTarget, scratch),
            size_of::<ScalarBinaryTarget>(),
            core::mem::align_of::<ScalarBinaryTarget>(),
            size_of::<[ExecutionWord; INTEGER_RUNNING_X_WORDS]>(),
            // SystemV, four I64 arguments and one I32 result. Callback statuses
            // are success, mismatch, before-instruction and incident. The
            // generated body reports an incident with its distinct status 5.
            1,
            4,
            64,
            32,
            0,
            1,
            2,
            3,
            5,
        ] {
            digest.update((value as u64).to_le_bytes());
        }
    }
    digest.update(ABI_MAGIC);
    for requirement in [
        integer_provider_requirements().runtime_ctx(),
        integer_provider_requirements().code_ctx(),
        integer_provider_requirements().native_frame(),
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
    for value in [
        offset_of!(RuntimePrefix, interrupt),
        offset_of!(FramePrefix, x),
        offset_of!(FramePrefix, y),
        offset_of!(FramePrefix, parents),
        offset_of!(FramePrefix, parent_capacity),
        offset_of!(FramePrefix, metadata),
        offset_of!(FramePrefix, reductions),
        offset_of!(FramePrefix, observed_interrupt),
        offset_of!(FramePrefix, resume),
        offset_of!(FramePrefix, parent_count),
        size_of::<[u64; 4]>(),
        size_of::<[u64; INTEGER_RUNNING_X_WORDS]>(),
        size_of::<[u64; INTEGER_CURRENT_Y_WORDS]>(),
    ] {
        digest.update((value as u64).to_le_bytes());
    }
    // Explicit SystemV convention, public entry and private child-body calls,
    // I64 arguments, I32 return and exact exits.
    for value in [
        1u64,
        3,
        INTEGER_BODY_ARGUMENTS as u64,
        64,
        32,
        0,
        1,
        2,
        3,
        4,
    ] {
        digest.update(value.to_le_bytes());
    }
    for value in [
        offset_of!(CodePrefix, target),
        offset_of!(CodePrefix, forwarding_target),
        offset_of!(FramePrefix, child),
        offset_of!(FramePrefix, receipt),
        offset_of!(MachineChildTarget<'static>, body),
        offset_of!(MachineChildTarget<'static>, code),
        offset_of!(MachineChildTarget<'static>, view),
        offset_of!(MachineChildTarget<'static>, epoch),
        offset_of!(MachineChildTarget<'static>, source),
        offset_of!(MachineChildTarget<'static>, successor),
        offset_of!(MachineChildTarget<'static>, debit),
        offset_of!(MachineChildTarget<'static>, kind),
        size_of::<MachineChildTarget<'static>>(),
        offset_of!(MachineChildReceipt, entered),
        offset_of!(MachineChildReceipt, view),
        offset_of!(MachineChildReceipt, status),
        size_of::<MachineChildReceipt>(),
    ] {
        digest.update((value as u64).to_le_bytes());
    }
    {
        digest.update(
            b"forwarding-target.source-current-words-callable-epoch-trace-generation-debugger-strict-entry-body-debit-once.v1\0",
        );
        for value in [
            offset_of!(ArgumentForwardingTarget<'static>, valid),
            offset_of!(ArgumentForwardingTarget<'static>, source),
            offset_of!(ArgumentForwardingTarget<'static>, successor),
            offset_of!(ArgumentForwardingTarget<'static>, arguments),
            offset_of!(ArgumentForwardingTarget<'static>, ordinal),
            offset_of!(ArgumentForwardingTarget<'static>, debit),
            offset_of!(ArgumentForwardingTarget<'static>, callable_epoch),
            offset_of!(ArgumentForwardingTarget<'static>, trace_generation),
            offset_of!(ArgumentForwardingTarget<'static>, expected_trace_generation),
            offset_of!(ArgumentForwardingTarget<'static>, debugger_attached),
            size_of::<ArgumentForwardingTarget<'static>>(),
            core::mem::align_of::<ArgumentForwardingTarget<'static>>(),
        ] {
            digest.update((value as u64).to_le_bytes());
        }
    }
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

// Construct the same physical prefixes used by emission. All pointed-to
// storage is borrowed for one synchronous call and cannot escape the loan.
// Reader qualification outlives individual adapter borrows, so replacing its
// target can end one bank borrow without ending the original reader.
#[cfg(feature = "execution-word-jit")]
pub(crate) struct IntegerEntryInputs<'borrow, 'reader> {
    runtime: RuntimePrefix,
    code: CodePrefix,
    frame: FramePrefix,
    x: &'borrow mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
    y: &'borrow mut [ExecutionWord; INTEGER_CURRENT_Y_WORDS],
    parents: &'borrow mut [NativeIntegerParentWord],
    metadata: &'borrow mut [u64; 4],
    machine_child: Option<MachineChildInputs<'borrow>>,
    _forwarding_target: core::marker::PhantomData<&'borrow ArgumentForwardingTarget<'reader>>,
    #[cfg(feature = "scalar-bs-match-helper-jit")]
    _scalar_binary_target: core::marker::PhantomData<&'borrow ScalarBinaryTarget>,
}
#[cfg(feature = "execution-word-jit")]
impl<'borrow, 'reader> IntegerEntryInputs<'borrow, 'reader> {
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact entry borrows its independent banks and scalar inputs without another owner"
    )]
    pub(crate) fn new(
        epoch: &'borrow AtomicU64,
        x: &'borrow mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
        y: &'borrow mut [ExecutionWord; INTEGER_CURRENT_Y_WORDS],
        parents: &'borrow mut [NativeIntegerParentWord],
        metadata: &'borrow mut [u64; 4],
        reductions: i32,
        observed: u64,
        resume: u64,
        parent_count: usize,
        forwarding_target: Option<&'borrow ArgumentForwardingTarget<'reader>>,
    ) -> Option<Self> {
        if parents.len() > (1 << 20) || parent_count > parents.len() {
            return None;
        }
        fn header<T>(kind: AbiKind) -> AbiHeader {
            AbiHeader::new(
                kind,
                INTEGER_EXECUTION_PRODUCT.abi_version(),
                dreamvm_native_code::AbiLayout::of::<T>(),
            )
        }
        Some(Self {
            machine_child: None,
            _forwarding_target: core::marker::PhantomData,
            #[cfg(feature = "scalar-bs-match-helper-jit")]
            _scalar_binary_target: core::marker::PhantomData,
            runtime: RuntimePrefix {
                header: header::<RuntimePrefix>(AbiKind::RUNTIME_CTX),
                interrupt: epoch,
            },
            code: CodePrefix {
                header: header::<CodePrefix>(AbiKind::CODE_CTX),
                target: core::ptr::null(),
                #[cfg(feature = "scalar-bs-match-helper-jit")]
                scalar_binary_target: core::ptr::null(),
                forwarding_target: forwarding_target.map_or(core::ptr::null(), |target| {
                    core::ptr::from_ref(target).cast::<ArgumentForwardingTarget<'static>>()
                }),
            },
            frame: FramePrefix {
                header: header::<FramePrefix>(AbiKind::NATIVE_FRAME),
                child: core::ptr::null_mut(),
                receipt: core::ptr::null_mut(),
                x: x.as_mut_ptr().cast(),
                y: y.as_mut_ptr().cast(),
                parents: parents.as_mut_ptr().cast(),
                parent_capacity: parents.len() as u64,
                metadata,
                reductions: i64::from(reductions) as u64,
                observed_interrupt: observed,
                resume,
                parent_count: parent_count as u64,
            },
            x,
            y,
            parents,
            metadata,
        })
    }
    /// Install the already-qualified target for this synchronous entry.
    #[cfg(feature = "scalar-bs-match-helper-jit")]
    pub(crate) fn with_scalar_binary_target(mut self, target: &'borrow ScalarBinaryTarget) -> Self {
        self.code.scalar_binary_target = core::ptr::from_ref(target);
        self
    }

    pub(crate) fn banks_mut(
        &mut self,
    ) -> (
        &mut [ExecutionWord; INTEGER_RUNNING_X_WORDS],
        &mut [ExecutionWord; INTEGER_CURRENT_Y_WORDS],
        &mut [NativeIntegerParentWord],
        &mut [u64; 4],
    ) {
        (
            &mut *self.x,
            &mut *self.y,
            &mut *self.parents,
            &mut *self.metadata,
        )
    }
    pub(crate) fn child_contexts(&mut self) -> (&CodePrefix, &mut FramePrefix) {
        (&self.code, &mut self.frame)
    }
    /// The private body borrows only prefixes made by this adapter. Its
    /// completed-CLIF proof forbids writes to these headers during a call.
    pub(crate) fn private_body_geometry(&self) -> bool {
        let requirements = integer_provider_requirements();
        self.runtime
            .header
            .check(requirements.runtime_ctx())
            .is_ok()
            && self.code.header.check(requirements.code_ctx()).is_ok()
            && self.frame.header.check(requirements.native_frame()).is_ok()
    }
    pub(crate) fn with_machine_child(
        mut self,
        target: &'borrow MachineChildTarget<'borrow>,
        frame: &'borrow mut FramePrefix,
        receipt: &'borrow mut MachineChildReceipt,
    ) -> Self {
        self.machine_child = Some(MachineChildInputs {
            target,
            frame,
            receipt,
        });
        self
    }
    pub(crate) fn machine_child_receipt(&self) -> Option<MachineChildReceipt> {
        self.machine_child.as_ref().map(|child| *child.receipt)
    }

    /// Prepare the frame for the next machine call.
    ///
    /// The bank pointers are re-derived last, from the stored borrows, so no
    /// safe reborrow (`banks_mut`, the metadata reads above) is newer than the
    /// pointers the generated body writes through.
    pub(crate) fn refresh(&mut self) -> bool {
        let Ok(reductions) = i32::try_from(self.metadata[0] as i64) else {
            return false;
        };
        if self.metadata[3] > self.frame.parent_capacity {
            return false;
        }
        self.frame.reductions = i64::from(reductions) as u64;
        self.frame.resume = self.metadata[2];
        self.frame.parent_count = self.metadata[3];
        self.frame.x = self.x.as_mut_ptr().cast();
        self.frame.y = self.y.as_mut_ptr().cast();
        self.frame.parents = self.parents.as_mut_ptr().cast();
        self.frame.metadata = core::ptr::from_mut(&mut *self.metadata);
        if let Some(child) = &mut self.machine_child {
            self.code.target = core::ptr::from_ref(child.target).cast();
            self.frame.child = core::ptr::from_mut(&mut *child.frame);
            self.frame.receipt = core::ptr::from_mut(&mut *child.receipt);
        }
        true
    }
    pub(crate) fn contexts(&mut self) -> (*const u8, *const u8, *mut u8) {
        (
            core::ptr::from_ref(&self.runtime).cast(),
            core::ptr::from_ref(&self.code).cast(),
            core::ptr::from_mut(&mut self.frame).cast(),
        )
    }
}

#[cfg(all(test, feature = "execution-word-jit"))]
mod tests {
    use super::*;

    #[test]
    fn scalar_binary_product_does_not_change_the_default_prefix() {
        #[cfg(not(feature = "scalar-bs-match-helper-jit"))]
        {
            assert_eq!(size_of::<CodePrefix>(), 40);
            assert_eq!(
                INTEGER_EXECUTION_PRODUCT.abi_version(),
                AbiVersion::new(2, 1)
            );
        }
        #[cfg(feature = "scalar-bs-match-helper-jit")]
        {
            assert_eq!(size_of::<CodePrefix>(), 48);
            assert_eq!(
                INTEGER_EXECUTION_PRODUCT.abi_version(),
                AbiVersion::new(2, 2)
            );
            assert_eq!(offset_of!(CodePrefix, scalar_binary_target), 40);
        }
    }

    #[test]
    fn refresh_rederives_every_bank_pointer_after_a_safe_reborrow() {
        let epoch = AtomicU64::new(0);
        let nil = dreamvm_term::execution_word_proof().nil();
        let mut x = [nil; INTEGER_RUNNING_X_WORDS];
        let mut y = [nil; INTEGER_CURRENT_Y_WORDS];
        let mut parents = [NativeIntegerParentWord {
            y0: nil,
            return_coordinate: 0,
        }; 2];
        let mut metadata = [0; 4];
        let mut inputs = IntegerEntryInputs::new(
            &epoch,
            &mut x,
            &mut y,
            &mut parents,
            &mut metadata,
            0,
            0,
            0,
            0,
            None,
        )
        .expect("a well-formed parent bank");

        // A safe reborrow supersedes the raw pointers derived at construction.
        let _ = inputs.banks_mut();
        inputs.frame.x = core::ptr::null_mut();
        inputs.frame.y = core::ptr::null_mut();
        inputs.frame.parents = core::ptr::null_mut();
        inputs.frame.metadata = core::ptr::null_mut();
        assert!(inputs.refresh());

        assert_eq!(inputs.frame.x, inputs.x.as_mut_ptr().cast());
        assert_eq!(inputs.frame.y, inputs.y.as_mut_ptr().cast());
        assert_eq!(inputs.frame.parents, inputs.parents.as_mut_ptr().cast());
        assert_eq!(
            inputs.frame.metadata,
            core::ptr::from_mut(&mut *inputs.metadata)
        );
    }
}
