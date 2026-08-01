//! Cranelift-based function compiler for DREAM IR.
//!
//! ## How compilation works
//!
//! For each BEAM function, `JitCompiler::compile_function` performs:
//!
//! 1. Build a Cranelift `Function` + `FunctionBuilder`.
//! 2. For each IR instruction, emit Cranelift IR or call a Rust shim.
//! 3. Finalize and return a `CompiledFunction` with the native code ptr.
//!
//! ## Block termination tracking
//!
//! Cranelift's `FunctionBuilder::is_filled` is private. We track block
//! termination with a `block_terminated: bool` flag that is set whenever
//! we emit a terminator instruction (return, jump, brif) and cleared when
//! we switch to a new block.
//!
//! ## Calling convention
//!
//! `fn(frame_ptr: i64, ctx_ptr: i64) -> i64`
//! - frame_ptr: `*mut JitFrame`
//! - ctx_ptr: `*const JitCodeCtx`
//! - returns: status code (0=ok, 1=deopt, 2=exception)
//!
//! ## Y-register deopt
//!
//! The JIT can handle Y-registers in `Move`, `Allocate`/`Deallocate`,
//! and `InitYregs`. It cannot handle Y-registers as source operands in
//! comparison instructions (`IsEqExact`, `IsGe`, `IsLt`, `IsInteger`, `IsAtom`,
//! `SelectVal`) or as BIF arguments (`GcBif2`, `GcBif1`, `Bif2`, `Bif1`),
//! and cannot handle `Swap` between Y-registers. The pre-scan (`unsupported_name`)
//! catches these and deopts the whole function to the interpreter. This is
//! correct: the `encode_cmp_operand` and `materialize_two`/`materialize_one`
//! helpers would produce silent wrong results for Y-register inputs without the
//! deopt guard.

// `JitError` contains `cranelift_module::ModuleError` (136 bytes). Boxing
// the variant would improve ergonomics but changes the public API in a
// pre-1.0 crate; deferred to the v0.4 post-ship cleanup pass.
#![allow(clippy::result_large_err)]
// Several internal helpers (emit_move, materialize_two, materialize_one)
// pass the FunctionBuilder context and related fields as separate arguments
// to avoid borrowing conflicts (cannot have a compound context struct while
// mutably borrowing sub-fields). The argument counts are a direct consequence
// of Cranelift's builder API split.
#![allow(clippy::too_many_arguments)]
// Publication ownership uses Arc/Weak to retain immutable code bindings and
// audit/break slot cycles. The JIT hook remains scheduler-thread-affine; its
// existing unsafe-jit Send/Sync contract governs whole CompiledFunction moves.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
#[cfg(feature = "unsafe-jit")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, ExternalName, Function, InstBuilder, LibCall, MemFlagsData, SigRef,
    Signature, UserFuncName, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{ArenaMemoryProvider, JITBuilder, JITModule};
use cranelift_module::{DataDescription, FuncId, Linkage, Module, default_libcall_names};
use cranelift_object::object::{
    self, Object as _, ObjectSection as _, ObjectSymbol as _, RelocationEncoding, RelocationKind,
    RelocationTarget, SectionIndex, SectionKind, SymbolIndex, SymbolKind, SymbolScope,
};
use cranelift_object::{ObjectBuilder, ObjectModule};
use dreamvm_native_code::{
    ARTIFACT_MANIFEST_ENCODING_VERSION, AbiKind, AbiLayout, AbiRequirement,
    ArtifactAbiRequirements, ArtifactCallConvention as ManifestCallConvention, ArtifactDefinition,
    ArtifactDefinitionLinkage, ArtifactDimensions, ArtifactFunctionSymbol, ArtifactKeyDigest,
    ArtifactManifest, ArtifactManifestError, ArtifactMaterial, ArtifactObjectIdentity,
    ArtifactRelocation, ArtifactRelocationEncoding as ManifestRelocationEncoding,
    ArtifactRelocationKind, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity,
    HELPER_CATALOG_VERSION, NATIVE_ABI_VERSION, NativeFunctionIdentity, NativeFunctionRole,
    NativeHelper, PersistentArtifactError, PersistentArtifactKey, RuntimeHelperBinding,
    RuntimeIdentity, TargetSpec, UnsupportedTarget,
};
#[cfg(feature = "unsafe-jit")]
use dreamvm_native_code::{CodeCtx, NativeEntry, NativeFrame, NativeTarget};
#[cfg(feature = "unsafe-jit")]
use smallvec::SmallVec;

use dreamvm_bif_erlang::{BifTable, IntFastOp};
use dreamvm_interp::{CostModel, InterpError, NativeRecursionSite, StandardCost, call_function};
#[cfg(feature = "unsafe-jit")]
use dreamvm_interp::{
    DispatchStep, NativeRecursionYieldState, call_function_shared,
    call_function_shared_with_bif_table, call_function_shared_with_epoch_and_bif_table,
};
use dreamvm_ir::{
    BsMatchCommand, DreamModule, FunctionIr, Instruction, Label, Operand, OperandRole, Register,
};
use dreamvm_term::fixnum::{
    FIXNUM_MAX, FIXNUM_MIN, HEAP_TAG_MAX, NIL_WORD, SMALL_TAG, TAG_MASK, TAG_SHIFT,
};
use dreamvm_term::{AtomIndex, Term};

use crate::artifact_material::{ArtifactMaterialEncodingError, SerializedArtifactMaterial};
use crate::context::{
    CODE_CTX_LOCAL_CONTEXTS_OFFSET, CODE_CTX_MATERIALS_OFFSET, CODE_CTX_RUNTIME_OFFSET,
    CODE_CTX_SLOTS_OFFSET, CodeBinding, CodeBindingSpec, LocalContextBinding,
    MATERIAL_LITERAL_FLAG, MaterialOperand, MaterialRef, MaterializationStore,
    PublishedNativeTarget, RUNTIME_CTX_EPOCH_OFFSET, RUNTIME_CTX_HELPERS_OFFSET, register_binding,
    unregister_binding,
};
#[cfg(feature = "unsafe-jit")]
use crate::context::{JitCodeCtx, registered_code_ctx};
use crate::dispatch::{
    DISPATCH_SLOT_TARGET_OFFSET, DispatchSlot, DispatchTable, NATIVE_TARGET_CODE_CTX_OFFSET,
    NATIVE_TARGET_ENTRY_OFFSET,
};
#[cfg(feature = "unsafe-jit")]
use crate::static_catalog::{
    StaticArtifactCatalog, StaticBoundEntry, StaticEntryAdmission, StaticEntryFallback,
    linked_static_artifacts,
};

use crate::frame::{
    JITFRAME_BAIL, JITFRAME_DEOPT, JITFRAME_NATIVE_RECURSION_YIELD, JITFRAME_OK, JITFRAME_UNWIND,
    JITFRAME_YIELD,
};
#[cfg(feature = "unsafe-jit")]
use crate::frame::{
    JITFRAME_PROCESS_EXIT, JITFRAME_PROCESS_STEP_CONTINUE, JITFRAME_PROCESS_STEP_WAIT,
    JITFRAME_PROCESS_STEP_WAIT_TIMEOUT,
};
// These imports are only used in the unsafe-jit execution path.
#[cfg(feature = "unsafe-jit")]
use crate::frame::{JITFRAME_EXCEPTION, JitFrame, X_REG_COUNT};
#[cfg(feature = "unsafe-jit")]
use crate::shims::take_frame_exception;

// ---------------------------------------------------------------------------
// JitError
// ---------------------------------------------------------------------------

/// Errors produced by the JIT compiler.
#[derive(Debug, thiserror::Error)]
pub enum JitError {
    /// A BEAM opcode outside the supported JIT set was encountered.
    #[error("unsupported opcode for JIT: {name}")]
    UnsupportedOpcode {
        /// Opcode variant name.
        name: &'static str,
    },

    /// Cranelift module error.
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),

    /// The `JitCompiler` was poisoned by an earlier mid-finalize panic and
    /// can no longer be trusted to produce sound native code.
    ///
    /// `JITModule::finalize_definitions` runs Cranelift's relocation pass,
    /// which is not panic-safe: a panic mid-pass can leave the shared
    /// module's bookkeeping in an inconsistent state (a half-applied
    /// relocation, a partially-finalized segment, dangling `FuncId`
    /// registrations). Compiling more functions through such a module risks
    /// emitting subtly wrong code. After a [`FinalizePanicked`](Self::FinalizePanicked)
    /// the compiler marks itself poisoned; every subsequent compile returns
    /// this error so the JIT hook degrades all further compiles on this
    /// scheduler thread to interpreter-only.
    #[error("JIT compiler poisoned by an earlier mid-finalize panic")]
    CompilerPoisoned,

    /// Reserving the contiguous JIT code arena failed at compiler
    /// construction. The reservation is virtual `PROT_NONE` address space,
    /// so this does not happen on a healthy 64-bit host. Construction fails
    /// rather than silently falling back to per-segment memory mapping,
    /// whose independent placement can reintroduce a relocation overflow
    /// panic; the hook factory already treats failed construction as
    /// interpreter-only on that thread.
    #[error("JIT code arena reservation failed: {message}")]
    ArenaReservation {
        /// The underlying reservation error.
        message: String,
    },

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// Function atom index.
        name: AtomIndex,
        /// Function arity.
        arity: u32,
    },

    /// `JITModule::finalize_definitions` panicked. Cranelift's relocation
    /// pass unwraps instead of returning an error when a relocation cannot
    /// be applied. The overflow is structurally closed by placing all
    /// generated code in one contiguous arena reservation, but the catch
    /// stays: a finalize panic is a placement or backend failure, not a
    /// runtime invariant violation, and the right action is to degrade the
    /// affected function to interpreter-only and continue, which the hook's
    /// existing error arm already does. The `message` preserves the original
    /// panic payload for diagnosis.
    ///
    /// Receiving this error also poisons the `JitCompiler`: the shared
    /// `JITModule` cannot be trusted after a mid-finalize panic (Cranelift is
    /// not panic-safe), so every subsequent compile returns
    /// [`CompilerPoisoned`](Self::CompilerPoisoned) and degrades to the
    /// interpreter.
    #[error("JIT finalization panicked (degrading to interpreter): {message}")]
    FinalizePanicked {
        /// The original panic payload (typically a `String` from an unwrap).
        message: String,
    },
}

// ---------------------------------------------------------------------------
// CompiledFunction
// ---------------------------------------------------------------------------

/// A JIT-compiled BEAM function.
pub struct CompiledFunction {
    /// The native code entry point.
    /// Signature: `unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64`
    pub code_ptr: *const u8,
    /// The Cranelift `FuncId` of this function within the compiler's shared
    /// `JITModule`. Stable for the module's lifetime, so a later-compiled head
    /// can emit a native call to this function.
    pub func_id: FuncId,
    /// Name of the compiled function.
    pub name: AtomIndex,
    /// Arity of the compiled function.
    pub arity: u32,
    /// Native-call callees compiled as part of this function's region tree,
    /// owned here to keep their executable code and exact code bindings alive
    /// for as long as this function's native code can call them. Their
    /// executable code lives in the shared `JITModule`, not here.
    pub _native_callees: Vec<CompiledFunction>,
    /// True when this function was compiled in recursion mode (non-tail
    /// self-recursion): its native self-calls unwind to the interpreter on
    /// budget exhaustion or a specialization miss rather than deopt-re-running.
    /// The hook clamps such a function's native execution to a bounded
    /// reduction burst (bounding the machine-stack depth) and treats an
    /// `Unwound` outcome as a resume, not a re-run. A leaf function is `false`
    /// and keeps the deopt-re-run model.
    pub recursive: bool,
    /// True when this function was compiled through the scheduled-process
    /// entry. Such bodies may execute mailbox or send effects, so runtime
    /// misses exit through `JITFRAME_PROCESS_EXIT` with a precise interpreter
    /// resume point.
    pub process_aware: bool,
    /// For a mutual-recursion member: the `(name, arity)` of every member of
    /// the batch-compiled recursion SCC, entry-first (all share the same
    /// module). Empty for a leaf or a single-key self-recursion (which use
    /// the single-key demotion path). The hook keys the SCC's deopt backstop
    /// on the entry (`scc_group[0]`) and demotes the whole set together: a
    /// compiled member must never native-call a demoted member's stale code.
    pub scc_group: Vec<(AtomIndex, u32)>,
    /// True when this function natively lowered one or more cross-module
    /// `CallExt`/`CallExtOnly` sites. A cross-module caller must always hand a
    /// deopt back to the live interpreter so `CallExt` re-resolves against the
    /// process's current module table. The live hook now does the same for
    /// same-module leaves: it restores the original X arguments and lets the
    /// caller's dispatcher re-run the call in the existing process. Standalone
    /// execution still uses the context-free `call_function` fallback because
    /// it has no dispatcher to return to.
    pub has_ext_calls: bool,
    /// True when this function is a safe target for a native cross-module
    /// `CallExt` from another module's compiled body. Requires: not recursive
    /// (recursion-mode functions unwind, not return a value); makes no
    /// cross-module call itself (bounding foreign-`JitFrame` reasoning); is not
    /// a self-tail loop (it can yield and needs an interpreter call-site
    /// continuation to resume); and its whole transitive same-module tree is
    /// module-agnostic (no native-record opcode, because those shims read
    /// `JitFrame.module`, the caller's module when invoked over the caller's
    /// shared frame, which would resolve records against the wrong module). A
    /// module-agnostic leaf runs correctly over any caller's frame.
    pub ext_callable: bool,
    /// Internal summary for simple ext-call targets that can run as raw integer
    /// code in the caller. `None` for every general target.
    #[allow(dead_code)]
    pub(crate) raw_ext_fixnum: Option<ExtRawFixnumOp>,
    /// Shared fused-recursion body entry used to resume a typed native
    /// continuation. `None` for ordinary leaves and non-typed recursion.
    pub native_resume_code_ptr: Option<*const u8>,
    /// Exact code binding for `native_resume_code_ptr` when it is a private
    /// shared body rather than this function's public entry.
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    native_resume_binding: Option<Arc<CodeBinding>>,
    /// Continuation id metadata needed to materialize a parked typed native
    /// recursion state at an observability boundary.
    pub native_recursion_sites: Arc<[NativeRecursionSite]>,
    /// Immutable runtime/code binding passed beside the native frame.
    code_binding: Arc<CodeBinding>,
    /// Stable immutable publication descriptor for this entry and its exact
    /// code binding. Present whenever native execution is enabled.
    native_target: Option<Arc<PublishedNativeTarget>>,
}

#[cfg(feature = "unsafe-jit")]
#[derive(Clone, Copy)]
struct NativeCodeHandle {
    code_ptr: *const u8,
    code_ctx: *const JitCodeCtx,
}

impl CompiledFunction {
    #[cfg(feature = "unsafe-jit")]
    fn entry_handle(&self) -> NativeCodeHandle {
        NativeCodeHandle {
            code_ptr: self.code_ptr,
            code_ctx: self.code_binding.code_ctx(),
        }
    }

    #[cfg(feature = "unsafe-jit")]
    fn resume_handle(&self) -> Option<NativeCodeHandle> {
        self.native_resume_code_ptr
            .map(|code_ptr| NativeCodeHandle {
                code_ptr,
                code_ctx: self
                    .native_resume_binding
                    .as_ref()
                    .unwrap_or(&self.code_binding)
                    .code_ctx(),
            })
    }
}

#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
fn build_native_target(
    code_ptr: *const u8,
    binding: &Arc<CodeBinding>,
) -> Option<Arc<PublishedNativeTarget>> {
    // SAFETY: `code_ptr` comes from `JITModule::get_finalized_function` for a
    // function declared with `main_sig`, exactly the `NativeEntry` ABI.
    let entry: NativeEntry = unsafe { std::mem::transmute(code_ptr) };
    Some(Arc::new(PublishedNativeTarget::new(
        NativeTarget {
            entry,
            code_ctx: binding.code_ctx().cast(),
        },
        Arc::clone(binding),
    )))
}

#[cfg(not(feature = "unsafe-jit"))]
fn build_native_target(
    _code_ptr: *const u8,
    _binding: &Arc<CodeBinding>,
) -> Option<Arc<PublishedNativeTarget>> {
    None
}

fn publish_compiled(mut compiled: CompiledFunction) -> CompiledFunction {
    compiled.native_target = build_native_target(compiled.code_ptr, &compiled.code_binding);
    if let Some(target) = compiled.native_target.as_ref() {
        register_binding(compiled.code_ptr, &compiled.code_binding, target);
    }
    compiled
}

impl Drop for CompiledFunction {
    fn drop(&mut self) {
        unregister_binding(self.code_ptr);
    }
}

// SAFETY (unsafe-jit): code_ptr points to JIT'd code owned by the JITModule in
// JitCompiler. Its CodeBinding owns stable heap allocations for every runtime
// pointer supplied through the exact CodeCtx for as long as CompiledFunction exists.
// These impls are gated on the `unsafe-jit` feature because `code_ptr` is
// a raw function pointer, and Send/Sync for raw pointers requires unsafe.
#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
unsafe impl Send for CompiledFunction {}
#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
unsafe impl Sync for CompiledFunction {}

// ---------------------------------------------------------------------------
// JitCache
// ---------------------------------------------------------------------------

/// Process-local identity of one executable module generation.
///
/// Raw modules use the exact complete-input SHA-256 carried by
/// `BeamSourceIdentity`. Synthetic modules have no persistent identity and use
/// the discriminator created with their `DreamModule` metadata instead. The
/// latter is deliberately process-local and never becomes artifact identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RuntimeModuleIdentity {
    source: dreamvm_ir::BeamSourceIdentity,
    synthetic: Option<dreamvm_ir::SyntheticModuleGeneration>,
}

impl RuntimeModuleIdentity {
    fn of(module: &DreamModule) -> Self {
        let source = module.metadata.source_identity;
        let synthetic = match source {
            dreamvm_ir::BeamSourceIdentity::RawBeam(_) => None,
            dreamvm_ir::BeamSourceIdentity::Synthetic => Some(module.metadata.synthetic_generation),
        };
        Self { source, synthetic }
    }
}

/// Cache key: exact module generation + function identity + arity.
///
/// Old and current code can execute concurrently after a hot reload. The VM's
/// code-load epoch invalidates entries compiled before the reload, but both
/// generations can warm again under the new epoch. A generation-insensitive
/// MFA key would then let whichever body compiled first satisfy the other.
/// Exact source/process-local generation identity closes that hole.
///
/// `AtomIndex`'s `Eq` and `Hash` delegate to the wrapped `erly_symbols::Atom`
/// (see `dreamvm_term::AtomIndex` -- its `PartialEq` / `Hash` impls compare
/// and hash `self.atom`, not `self.packed`). Using `AtomIndex` directly in the
/// key therefore gives correct deduplication across module reloads and
/// differing generation/index values that represent the same atom name.
///
/// The original key was `(name.as_packed(), arity)`, which both dropped the
/// module and compared raw u64 packed bits: two `AtomIndex` values wrapping
/// the same atom but carrying different generation counters (e.g. after a
/// reload) or different table indices (table-free `pack(a, 0, 0)` vs.
/// intern-assigned `pack(a, N, G)`) would hash and compare differently,
/// causing spurious cache misses or stale interpreter-only marks.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    module: AtomIndex,
    generation: RuntimeModuleIdentity,
    function: AtomIndex,
    arity: u32,
}

impl CacheKey {
    fn mfa(&self) -> DispatchKey {
        (self.module.clone(), self.function.clone(), self.arity)
    }

    #[cfg(feature = "unsafe-jit")]
    fn is_for_module(&self, module: &DreamModule) -> bool {
        self.module == module.name && self.generation == RuntimeModuleIdentity::of(module)
    }
}

fn cache_key(module: &DreamModule, name: &AtomIndex, arity: u32) -> CacheKey {
    CacheKey {
        module: module.name.clone(),
        generation: RuntimeModuleIdentity::of(module),
        function: name.clone(),
        arity,
    }
}

/// Current-code external dispatch remains an MFA resolution point. Unlike a
/// local JIT cache entry, it does not represent an old frame's generation.
type DispatchKey = (AtomIndex, AtomIndex, u32);

fn dispatch_key(module: &AtomIndex, name: &AtomIndex, arity: u32) -> DispatchKey {
    (module.clone(), name.clone(), arity)
}

#[cfg(feature = "unsafe-jit")]
fn cache_key_is_current(
    key: &CacheKey,
    ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    live_process: bool,
) -> bool {
    let Some(module_table) = ctx.and_then(|ctx| ctx.module_table.as_ref()) else {
        // Standalone compiler/tests have no live code server. There is no
        // old/current distinction to enforce in that execution mode. A live
        // process without a module table fails closed instead of guessing.
        return !live_process;
    };
    module_table
        .get(&key.module)
        .is_some_and(|module| key.is_for_module(module))
}

#[cfg(feature = "unsafe-jit")]
fn module_is_current(
    module: &DreamModule,
    ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    live_process: bool,
) -> bool {
    let Some(module_table) = ctx.and_then(|ctx| ctx.module_table.as_ref()) else {
        return !live_process;
    };
    static_module_matches_current(module, module_table.get(&module.name).map(Arc::as_ref))
}

#[cfg(feature = "unsafe-jit")]
fn static_module_matches_current(module: &DreamModule, current: Option<&DreamModule>) -> bool {
    current.is_some_and(|current| {
        RuntimeModuleIdentity::of(current) == RuntimeModuleIdentity::of(module)
    })
}

#[cfg(all(feature = "unsafe-jit", test))]
fn static_module_is_current(
    module: &DreamModule,
    ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
) -> bool {
    let current = ctx
        .and_then(|ctx| ctx.module_table.as_ref())
        .and_then(|module_table| module_table.get(&module.name))
        .map(Arc::as_ref);
    static_module_matches_current(module, current)
}

#[derive(Clone, Copy)]
pub(crate) struct ExtRawFixnumOp {
    op: IntFastOp,
    a_x: usize,
    b_x: usize,
    dst_x: usize,
    reduction_cost: i32,
}

/// Cross-module `CallExt` target descriptor visible to a caller compile.
#[derive(Clone, Copy)]
pub struct ExtTargetView {
    /// Whether the callee is safe to call from another module's native body.
    pub ext_callable: bool,
    raw_fixnum: Option<ExtRawFixnumOp>,
    /// Finalized native entry for the callee, when the view's builder has one
    /// (the hook's cache does; `ExtTargetView::new` leaves it null). The slot
    /// resolves this through the live binding registry and retains the complete
    /// immutable entry/context target.
    code_ptr: *const u8,
}

impl ExtTargetView {
    /// Build a normal cross-module target descriptor.
    pub fn new(ext_callable: bool) -> Self {
        Self {
            ext_callable,
            raw_fixnum: None,
            code_ptr: std::ptr::null(),
        }
    }

    /// Attach the callee's finalized native entry (slot seeding).
    pub fn with_code_ptr(mut self, code_ptr: *const u8) -> Self {
        self.code_ptr = code_ptr;
        self
    }
}

/// Cross-module `CallExt` target view: maps a callee
/// `(module, func, arity)` to its already-compiled target descriptor.
///
/// Built by the leaf-JIT hook from its `JitCache` and threaded into
/// [`JitCompiler::compile_function_with_ext`]: a `CallExt`/`CallExtOnly`
/// resolves through the target's persistent dispatch slot, and a present and
/// `ext_callable` target whose code is finalized is seeded into that slot (via
/// one immutable `NativeTarget` pointer) at caller-compile time so the first
/// native call goes straight through.
pub type ExtView = HashMap<DispatchKey, ExtTargetView>;

/// Count of functions that took the cross-module `CallExt` native-lowering path
/// (P1/P2), across every thread's compiler. Observability for tests + the perf
/// lab: a nonzero count proves the ext-caller path activated (vs. a silent
/// deopt-to-interpreter fallback). Monotonic, process-global, `Relaxed` (a
/// diagnostic counter with no ordering obligations).
static EXT_CALLER_LOWERINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return how many functions have native-lowered a cross-module
/// `CallExt`/`CallExtOnly` in this process.
pub fn ext_caller_lowerings() -> u64 {
    EXT_CALLER_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Count of static BIF `CallExt` sites lowered directly in native code.
///
/// The first admitted case is `erlang:++/2`, used by ordinary list append and
/// by the `callext_bif` perf row. Diagnostic only, `Relaxed`.
static STATIC_BIF_CALLEXT_LOWERINGS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Return the number of static BIF `CallExt` sites lowered in this process.
pub fn static_bif_callext_lowerings() -> u64 {
    STATIC_BIF_CALLEXT_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Count of retained static entries that completed natively without deopting.
///
/// This diagnostic is monotonic and process-global. A completion rules out a
/// bytecode replay after a native guard miss, which lets generated-executable
/// tests prove that a linked entry actually ran.
static STATIC_ENTRY_NATIVE_COMPLETIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Count of dynamically compiled entries that completed without deopting.
///
/// This diagnostic complements the retained-entry counter so generated
/// executable tests can prove that an exact-source variant used the ordinary
/// hot dynamic tier rather than retained text or bytecode replay.
#[cfg(feature = "test-observability")]
static DYNAMIC_ENTRY_NATIVE_COMPLETIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Count of retained static recursion continuations re-entered natively.
///
/// A nonzero delta proves a parked retained SCC resumed through its linked
/// wrapper instead of materializing its continuation into interpreter frames.
static STATIC_ENTRY_NATIVE_RESUMES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Return how many retained static entries have been invoked in this process.
#[doc(hidden)]
pub fn static_entry_native_attempts() -> u64 {
    STATIC_ENTRY_NATIVE_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many retained static entries completed natively in this process.
#[doc(hidden)]
pub fn static_entry_native_completions() -> u64 {
    STATIC_ENTRY_NATIVE_COMPLETIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many dynamically compiled entries completed natively.
#[doc(hidden)]
#[cfg(feature = "test-observability")]
pub fn dynamic_entry_native_completions() -> u64 {
    DYNAMIC_ENTRY_NATIVE_COMPLETIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many retained static recursion continuations resumed natively.
#[doc(hidden)]
pub fn static_entry_native_resumes() -> u64 {
    STATIC_ENTRY_NATIVE_RESUMES.load(std::sync::atomic::Ordering::Relaxed)
}

static STATIC_ENTRY_NATIVE_ATTEMPTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Monotonic counter of recursion-SCC batch compiles (self-recursion, mutual
/// non-tail recursion, and tail-call cycles). Incremented once per
/// [`compile_scc`] call; read by activation tests to prove a bench workload
/// really did take the native recursion path (not a silent deopt). Diagnostic
/// only, `Relaxed`.
static RECURSIVE_SCC_LOWERINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of recursion-SCC batch compiles this process has
/// performed, including self, mutual, and tail-call cycles.
pub fn recursive_scc_lowerings() -> u64 {
    RECURSIVE_SCC_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Monotonic count of exact-generation entries inserted into a JIT cache.
/// Diagnostic only; activation tests use it to rule out interpreter-only
/// success when exercising cache identity.
static JIT_CACHE_INSERTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of exact-generation JIT cache insertions in this process.
pub fn jit_cache_insertions() -> u64 {
    JIT_CACHE_INSERTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Monotonic counter of Tier-2 unboxed-lattice activations. Incremented once
/// per self-tail loop whose loop-header PHI is established, and once per
/// straight-line leaf region that keeps raw fixnum values between BIF ops.
/// Read by activation tests to prove a workload really did take the lattice
/// path. Diagnostic only, `Relaxed`.
static LATTICE_ACTIVATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of regions that activated the unboxed lattice in this
/// process.
pub fn lattice_activations() -> u64 {
    LATTICE_ACTIVATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Cache mapping exact module generations and function identities to outcomes.
pub struct JitCache {
    /// Functions successfully JIT-compiled.
    compiled: HashMap<CacheKey, CompiledFunction>,
    /// Functions where compilation failed (interpreter-only fallback).
    interpreter_only: HashMap<CacheKey, ()>,
    /// Graveyard of DEMOTED (evicted) compiled functions, kept alive until the
    /// next code-load epoch clear (cross-module UAF guard).
    ///
    /// A cross-module `CallExt` caller can retain a direct reference to a callee's
    /// finalized entry and exact context. The callee is a SHARED cache entry
    /// (owned here, not in the caller's `_native_callees`), so the deopt backstop
    /// dropping it (a thrashing leaf, or a demoted recursion set) while a caller
    /// still references it would invalidate that live native target.
    /// Eviction does NOT bump the epoch, so the whole-cache `sync_epoch` clear
    /// cannot cover it. Instead, an evicted entry is RETAINED here (its executable
    /// code already lives forever in the `JITModule`; the binding supplies its
    /// runtime context), so every reference stays valid for the current epoch. Cleared with
    /// the rest of the cache on an epoch bump, when every caller is dropped too --
    /// so no retained reference can outlive the graveyard.
    retired: Vec<CompiledFunction>,
    /// Versioned per-MFA dispatch slots. Persistent across cache clears: a
    /// clear resets every slot to the interpreter trampoline but the slot
    /// allocations survive. Compiled callers name slots by ordinal through
    /// immutable code bindings, which retain their own referenced slots. See
    /// `crate::dispatch` for the lifetime invariant.
    pub dispatch: DispatchTable,
}

enum JitCacheLookup<'a> {
    Compiled(#[allow(dead_code)] &'a CompiledFunction),
    InterpreterOnly,
    Unknown,
}

impl JitCache {
    /// Create an empty cache.
    pub fn new() -> Self {
        Self {
            compiled: HashMap::new(),
            interpreter_only: HashMap::new(),
            retired: Vec::new(),
            dispatch: DispatchTable::default(),
        }
    }

    /// Evict a compiled entry but KEEP IT ALIVE in the graveyard so any baked
    /// cross-module reference to its `FuncId` / literals stays valid until the
    /// next epoch clear. Used by the deopt backstop instead of a bare
    /// `compiled.remove(..)` drop. A no-op if the key is not compiled.
    ///
    /// The key's dispatch slot (if any caller referenced it) returns to the
    /// interpreter trampoline in the same step, so a demoted callee is never
    /// entered natively through a slot again this generation.
    fn retire_key(&mut self, key: &CacheKey) {
        if let Some(c) = self.compiled.remove(key) {
            // Old and current generations can coexist under one MFA. Do not
            // clear a slot that already points at the other generation.
            if let Some(target) = c.native_target.as_deref() {
                self.dispatch
                    .clear_target_ptr_if(&key.mfa(), std::ptr::from_ref(&target.target));
            }
            self.retired.push(c);
        }
    }

    /// Retire one exact module generation's compiled function.
    pub fn retire(&mut self, module: &DreamModule, name: &AtomIndex, arity: u32) {
        self.retire_key(&cache_key(module, name, arity));
    }

    fn lookup(&self, key: &CacheKey) -> JitCacheLookup<'_> {
        if let Some(compiled) = self.compiled.get(key) {
            JitCacheLookup::Compiled(compiled)
        } else if self.interpreter_only.contains_key(key) {
            JitCacheLookup::InterpreterOnly
        } else {
            JitCacheLookup::Unknown
        }
    }

    /// True if the function has been compiled or attempted.
    pub fn is_known(&self, module: &DreamModule, name: &AtomIndex, arity: u32) -> bool {
        let key = cache_key(module, name, arity);
        self.compiled.contains_key(&key) || self.interpreter_only.contains_key(&key)
    }

    /// Mark a function as interpreter-only.
    fn mark_interpreter_only(&mut self, module: &DreamModule, name: &AtomIndex, arity: u32) {
        self.interpreter_only
            .insert(cache_key(module, name, arity), ());
    }

    /// Get the compiled entry if available.
    pub fn get_compiled(
        &self,
        module: &DreamModule,
        name: &AtomIndex,
        arity: u32,
    ) -> Option<&CompiledFunction> {
        self.compiled.get(&cache_key(module, name, arity))
    }

    /// True if the function is interpreter-only.
    pub fn is_interpreter_only(&self, module: &DreamModule, name: &AtomIndex, arity: u32) -> bool {
        self.interpreter_only
            .contains_key(&cache_key(module, name, arity))
    }

    /// Drop every compiled entry and interpreter-only mark.
    ///
    /// The leaf-JIT hook calls this when its VM's code-load epoch moves. Exact
    /// generation keys prevent old/current aliasing after the clear, while the
    /// clear itself invalidates bodies and dispatch state compiled under the old
    /// epoch. Both buckets are wiped so each surviving generation re-warms and
    /// re-evaluates any interpreter-only decision in the new epoch.
    pub fn clear(&mut self) {
        // Slots FIRST: every dispatch slot returns to the interpreter
        // trampoline before the compiled entries (and their code bindings)
        // it may point at are dropped. The slot allocations themselves
        // persist (generations are advanced by the epoch-owning caller --
        // `sync_epoch` -- which knows the new epoch value); see
        // `crate::dispatch`.
        self.dispatch.clear_all_entries();
        self.compiled.clear();
        self.interpreter_only.clear();
        // Safe to drop the graveyard here: an epoch bump drops every caller too
        // (whole-cache clear), so no baked cross-module reference to a retired
        // entry's binding can outlive this point.
        self.retired.clear();
    }
}

impl Default for JitCache {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for JitCache {
    fn drop(&mut self) {
        // Break binding -> slot -> published-target -> binding cycles before
        // Rust drops the cache fields in declaration order.
        self.dispatch.clear_all_entries();
    }
}

// ---------------------------------------------------------------------------
// JitCompiler
// ---------------------------------------------------------------------------

/// Virtual address-space reservation, in bytes, for each `JitCompiler`'s code
/// arena (one per scheduler-thread hook).
///
/// MUST stay <= 2 GiB: every function and data blob the module emits is
/// placed inside this single contiguous `ArenaMemoryProvider` reservation,
/// which keeps every module-internal x86_64 PC-rel32 relocation (colocated
/// JIT->JIT `call`s and `return_call` tail calls) within +/-2 GiB reach and
/// structurally eliminates the mid-finalize relocation-overflow panic
/// ([`JitError::FinalizePanicked`]). Host shims and libcalls are
/// non-colocated (absolute-address indirect calls), so they are never
/// distance-limited.
///
/// 1 GiB is orders of magnitude above observed JIT code volume. The arena is
/// reserved `PROT_NONE` and committed page-by-page as segments are opened, so
/// the constant costs address space, not RSS. Exhausting it surfaces as a
/// typed `ModuleError` from `define_function` (interpreter fallback for that
/// function), not a panic.
const JIT_ARENA_RESERVE_BYTES: usize = 1 << 30;

/// The Cranelift-backed JIT compiler.
pub struct JitCompiler {
    jit_module: JITModule,
    /// The BIF table, held for COMPILE-TIME classification only (Tier-2): the
    /// `GcBif2`/`GcBif1` lowering consults `BifTable::int_fast_op` to decide
    /// whether a BIF has an inline small-integer form worth specialising. `BifRef`
    /// indices are inventory-deterministic, so this table's classification matches
    /// the runtime table's. Execution still places the process's own BIF table in
    /// the call-scoped native frame; this one is never called on the hot path.
    bif_table: Arc<BifTable>,
    /// Set after a [`JitError::FinalizePanicked`]: cranelift is not
    /// panic-safe, so a mid-finalize panic can leave the shared `JITModule`'s
    /// bookkeeping inconsistent. Once poisoned, every subsequent compile
    /// returns [`JitError::CompilerPoisoned`] so the hook degrades all
    /// further compiles on this scheduler thread to interpreter-only. See
    /// [`JitError::CompilerPoisoned`] for the BEAM-compat reasoning.
    poisoned: bool,
}

impl JitCompiler {
    /// Create a new `JitCompiler`.
    ///
    /// `bif_table` is held for compile-time `int_fast_op` classification (the
    /// integer specialization path); execution places the process's own table
    /// in the call-scoped `JitFrame`.
    ///
    /// # Errors
    ///
    /// Returns [`JitError::Module`] if Cranelift cannot initialize the JIT
    /// module, or [`JitError::ArenaReservation`] if the contiguous code arena
    /// cannot be reserved.
    pub fn new(bif_table: Arc<BifTable>) -> Result<Self, JitError> {
        // Cranelift's x86_64 `return_call` lowering requires frame pointers.
        // Tail-cycle SCCs use `return_call`; release A/B keeps fib and mutual
        // recursion neutral while cutting `jit_tailchain` roughly in half.
        let mut jit_builder = JITBuilder::with_flags(
            &[("preserve_frame_pointers", "true")],
            cranelift_module::default_libcall_names(),
        )?;

        // Place ALL generated code in one contiguous up-front reservation.
        // The default `SystemMemoryProvider` mmaps segments independently, so
        // two JIT functions could land >2 GiB apart under ASLR and a
        // colocated (`Linkage::Local`) JIT->JIT call's PC-rel32 relocation
        // would overflow -- cranelift's relocation pass `unwrap()`s on that,
        // the historical `FinalizePanicked` source. See
        // `JIT_ARENA_RESERVE_BYTES` for the sizing contract.
        let arena =
            ArenaMemoryProvider::new_with_size(JIT_ARENA_RESERVE_BYTES).map_err(|error| {
                JitError::ArenaReservation {
                    message: error.to_string(),
                }
            })?;
        jit_builder.memory_provider(Box::new(arena));

        let jit_module = JITModule::new(jit_builder);
        Ok(Self {
            jit_module,
            bif_table,
            poisoned: false,
        })
    }

    /// Compile one function by name from `module` (no cross-module context).
    ///
    /// The public entry keeps its stable signature; cross-module `CallExt`
    /// lowering is only reachable via [`Self::compile_function_with_ext`]
    /// with an ext view from the hook's cache. With an empty view, a
    /// `CallExt` stays unsupported (interpreter-only), which is what every
    /// standalone and test caller wants.
    ///
    /// # Errors
    ///
    /// Returns [`JitError::FunctionNotFound`] when the function is absent,
    /// [`JitError::UnsupportedOpcode`] when any instruction in the region
    /// cannot be lowered safely, [`JitError::FinalizePanicked`] when
    /// Cranelift's relocation pass panics (also poisons the compiler), or
    /// [`JitError::CompilerPoisoned`] once a prior finalize panic poisoned
    /// this compiler.
    pub fn compile_function(
        &mut self,
        module: &DreamModule,
        name: AtomIndex,
        arity: u32,
    ) -> Result<CompiledFunction, JitError> {
        if self.poisoned {
            return Err(JitError::CompilerPoisoned);
        }
        // No epoch -> the ext-caller path is never taken, so the scratch
        // dispatch table is never populated.
        let mut scratch_dispatch = DispatchTable::default();
        match self.compile_function_with_ext_inner(
            module,
            name,
            arity,
            &ExtView::new(),
            None,
            &mut scratch_dispatch,
        ) {
            Ok(compiled) => Ok(compiled),
            Err(JitError::FinalizePanicked { message }) => {
                self.poisoned = true;
                Err(JitError::FinalizePanicked { message })
            }
            Err(error) => Err(error),
        }
    }

    /// Compile one function, threading a cross-module `CallExt` target view.
    ///
    /// `ext_view` maps a callee `(module, func, arity)` to its target
    /// descriptor (`ext_callable`, seed `code_ptr`); the hook builds it from
    /// its `JitCache` before every compile. A head containing a cross-module
    /// `CallExt`/`CallExtOnly` compiles via the dedicated ext-caller path
    /// (epoch-guarded dispatch-slot calls); anything else takes the shipped
    /// recursion, inline, native, or leaf path (which still rejects
    /// `CallExt`, keeping it interpreter-only).
    ///
    /// If the underlying Cranelift finalize step panics (see
    /// [`JitError::FinalizePanicked`]), the compiler marks itself poisoned
    /// and every subsequent compile returns [`JitError::CompilerPoisoned`] so
    /// the hook degrades all further compiles on this scheduler thread to
    /// interpreter-only. Cranelift is not panic-safe; the shared `JITModule`
    /// cannot be trusted after a mid-finalize panic, so continuing to compile
    /// through it risks silently wrong code.
    ///
    /// # Errors
    ///
    /// See [`Self::compile_function`] for the error cases.
    pub fn compile_function_with_ext(
        &mut self,
        module: &DreamModule,
        name: AtomIndex,
        arity: u32,
        ext_view: &ExtView,
        code_load_epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        dispatch: &mut DispatchTable,
    ) -> Result<CompiledFunction, JitError> {
        if self.poisoned {
            return Err(JitError::CompilerPoisoned);
        }
        match self.compile_function_with_ext_inner(
            module,
            name,
            arity,
            ext_view,
            Some(code_load_epoch),
            dispatch,
        ) {
            Ok(compiled) => Ok(compiled),
            Err(JitError::FinalizePanicked { message }) => {
                // The shared JITModule may now be in an inconsistent state.
                // Poison the compiler so every subsequent compile degrades to
                // interpreter (BEAM-compat: never emit potentially-corrupted
                // JIT code). The historical panic source (PC-rel32 overflow)
                // is closed by the arena reservation in `new`; this poison is
                // the defense-in-depth backstop for any other non-panic-safe
                // finalize failure.
                self.poisoned = true;
                Err(JitError::FinalizePanicked { message })
            }
            Err(e) => Err(e),
        }
    }

    /// Compile one function for execution from a scheduled process context.
    ///
    /// Process-aware bodies may lower receive and send opcodes. Runtime misses
    /// therefore exit through process resume records instead of pure deopt
    /// retry.
    ///
    /// # Errors
    ///
    /// See [`Self::compile_function`] for the error cases.
    pub fn compile_process_function(
        &mut self,
        module: &DreamModule,
        name: AtomIndex,
        arity: u32,
    ) -> Result<CompiledFunction, JitError> {
        if self.poisoned {
            return Err(JitError::CompilerPoisoned);
        }
        match self.compile_process_function_inner(module, name, arity) {
            Ok(compiled) => Ok(compiled),
            Err(JitError::FinalizePanicked { message }) => {
                self.poisoned = true;
                Err(JitError::FinalizePanicked { message })
            }
            Err(e) => Err(e),
        }
    }

    fn compile_process_function_inner(
        &mut self,
        module: &DreamModule,
        name: AtomIndex,
        arity: u32,
    ) -> Result<CompiledFunction, JitError> {
        let func_ir = module
            .functions
            .iter()
            .find(|f| f.name == name && f.arity == arity)
            .ok_or_else(|| JitError::FunctionNotFound {
                name: name.clone(),
                arity,
            })?
            .clone();
        let (start_ip, end_ip) = function_instruction_range(module, &func_ir);
        let instrs = &module.instructions[start_ip..end_ip];
        let bif_table = Arc::clone(&self.bif_table);
        compile_process_one(
            &mut self.jit_module,
            module,
            &func_ir,
            start_ip,
            instrs,
            &bif_table,
        )
    }

    fn compile_function_with_ext_inner(
        &mut self,
        module: &DreamModule,
        name: AtomIndex,
        arity: u32,
        ext_view: &ExtView,
        code_load_epoch: Option<&Arc<dreamvm_interp::CodeLoadEpoch>>,
        dispatch: &mut DispatchTable,
    ) -> Result<CompiledFunction, JitError> {
        let func_ir = module
            .functions
            .iter()
            .find(|f| f.name == name && f.arity == arity)
            .ok_or_else(|| JitError::FunctionNotFound {
                name: name.clone(),
                arity,
            })?
            .clone();

        let (start_ip, end_ip) = function_instruction_range(module, &func_ir);
        let instrs = &module.instructions[start_ip..end_ip];

        // CROSS-MODULE CALLER (P1/P2, incl. MIXED heads #110). If the head makes a
        // cross-module call, try the dedicated ext-caller path FIRST. Admission has
        // two legs, validated independently:
        //   - the EXT leg (`plan_ext_caller`): every `CallExt`/`CallExtOnly` target
        //     must be already-compiled + `ext_callable` in `ext_view`; and
        //   - the LOCAL leg (`plan_local_natives`, with `ext_caller = true`): any
        //     same-module `Call`/`CallOnly` in the head lowers by its existing path
        //     (inline / native call / native tail call), each callee tree ext-FREE.
        // A head that MIXES a local same-module call with a cross-module call is now
        // admitted -- the union of {local native/inline targets, epoch-guarded ext
        // targets} lowers over the shared frame, each site by its existing emitter.
        // `Defer` (an ext target not yet warm) returns a distinct error so the hook
        // keeps asking (OTP late-binding); `Reject` (a permanent ext non-target)
        // falls through to the normal path, which rejects the `CallExt`, keeping the
        // head interpreter_only. If the LOCAL leg cannot be native-lowered
        // (recursive / impure / a callee that itself makes a cross-module call), the
        // planning error propagates -> the head stays interpreter_only (the correct
        // deopt: a mixed head can never take the shipped recursion/leaf path, which
        // rejects `CallExt` outright, so propagating is equivalent to falling
        // through). STILL on deopt: unknown/uncompiled/recursive/impure ext or local
        // targets, native-record opcodes (module-agnostic constraint), a nested
        // (non-head-level) cross-module call, or a callee not co-resident in this
        // thread's cache at compile time.
        let head_has_ext = instrs.iter().any(|i| {
            matches!(
                i,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            ) && !is_static_append_call_ext(i)
                && !is_never_returning_error_call(i)
        });
        if head_has_ext && let Some(code_load_epoch) = code_load_epoch {
            match plan_ext_caller(
                instrs,
                ext_view,
                self.bif_table.as_ref(),
                code_load_epoch,
                dispatch,
            ) {
                ExtPlan::Reject => {} // fall through to the normal (rejecting) path
                ExtPlan::Admitted(ext) => {
                    let label_map: HashMap<u32, &FunctionIr> =
                        module.functions.iter().map(|f| (f.entry.0, f)).collect();
                    // Plan + compile the head's LOCAL same-module native targets
                    // (empty for a pure-leaf ext caller; non-empty for a mixed head).
                    // `ext_caller = true` tolerates the head-level cross-module sites
                    // in the inlinability pre-scan (they lower via `ext`, not inline).
                    let (native_map, owned_callees) = self.plan_local_natives(
                        module,
                        &func_ir,
                        instrs,
                        &label_map,
                        ext_view,
                        Some(code_load_epoch),
                        true,
                    )?;
                    let mut compiled = compile_one_ext(
                        &mut self.jit_module,
                        module,
                        &func_ir,
                        instrs,
                        &native_map,
                        &ext,
                        true,
                        self.bif_table.as_ref(),
                    )?;
                    compiled._native_callees = owned_callees;
                    // `compile_one_ext` set `has_ext_calls` from the non-empty ext
                    // slots; `ext_callable` stays false (a function that itself makes
                    // a cross-module call is never a cross-module TARGET).
                    EXT_CALLER_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Ok(compiled);
                }
            }
            // Reject falls through: the normal path rejects the CallExt.
        }

        if let Some(plan) = list_filter_rem_ne_zero_plan(&func_ir, instrs, self.bif_table.as_ref())
        {
            return compile_list_filter_rem_ne_zero(&mut self.jit_module, module, &func_ir, plan);
        }

        // RECURSION MODE (Shape-1 non-tail recursion, self OR mutual). If the head
        // participates in a closed local recursion SCC, batch-compile the whole
        // set with unwind-to-interpreter semantics and NO S3a inlining / S3d
        // native targets (member-calls lower to native calls that unwind on
        // budget/burst/spec-miss). `|S|=1` (a depth-1 self-`Call`) is the natural
        // special case -- ONE code path. Return the REQUESTED member (entry) with
        // its siblings owned in `_native_callees` so their exact code bindings
        // outlive the code even for a standalone caller; the hook drains them into their
        // own cache entries so a direct sibling call finds compiled code.
        if let Some(members) = recursion_scc(module, &func_ir, self.bif_table.as_ref()) {
            // Plan any non-member native call-outs (e.g. sieve's list-comprehension
            // helper). `Some` -> proceed to `compile_scc` with the resolved map;
            // `None` -> a call-out target could not be lowered to a single-shot
            // native callee, so recursion mode cannot represent this SCC and we
            // fall through to the leaf path (the prior behaviour: a bouncing
            // self-call). A pure self / mutual recursion has no call-outs and gets
            // `Some(empty)`.
            if let Some((call_out_map, mut call_out_callees)) =
                self.plan_recursion_call_outs(module, &members, ext_view, code_load_epoch)?
            {
                let mut compiled = compile_scc(
                    &mut self.jit_module,
                    module,
                    &members,
                    &call_out_map,
                    self.bif_table.as_ref(),
                )?;
                // `compile_scc` returns entry-first (matching `members`, which
                // starts at the requested head). The entry owns the siblings AND
                // the call-out callees so their bindings + code outlive it.
                let mut entry = compiled.remove(0);
                entry._native_callees = compiled;
                entry._native_callees.append(&mut call_out_callees);
                return Ok(entry);
            }
            // else: fall through to the leaf path below.
        }

        // S3d compile-graph. Plan + compile which local callees are reached by a
        // native JIT->JIT call (a pure-local head has no cross-module leg, so
        // `ext_caller = false`). Shared with the mixed-head ext path above.
        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let (native_map, owned_callees) = self.plan_local_natives(
            module,
            &func_ir,
            instrs,
            &label_map,
            ext_view,
            code_load_epoch,
            false,
        )?;

        let mut compiled = compile_one(
            &mut self.jit_module,
            module,
            &func_ir,
            instrs,
            &native_map,
            self.bif_table.as_ref(),
        )?;
        compiled._native_callees = owned_callees;
        // Classify this function as a cross-module `CallExt` TARGET (P2): safe to
        // native-call from another module's compiled body iff it is non-recursive,
        // makes no cross-module call itself, and its whole transitive tree is
        // module-agnostic (no native-record opcode, which reads `JitFrame.module`).
        // S3b self-tail loops are excluded even though they are not marked
        // `recursive`: they can return `JITFRAME_YIELD`, which the live
        // interpreter seam can resume at a call site but an in-native ext caller
        // cannot resume without spilling its continuation.
        compiled.ext_callable = !compiled.recursive
            && !compiled.has_ext_calls
            && !has_self_tail_backedge(module, &func_ir)
            && region_module_agnostic(module, &func_ir);
        Ok(compiled)
    }

    /// Test-only hook: flip the compiler into the poisoned state so a test can
    /// assert the public contract (a poisoned compiler degrades every
    /// subsequent compile to [`JitError::CompilerPoisoned`] instead of
    /// emitting potentially-corrupted native code through the shared
    /// `JITModule`).
    ///
    /// Production code never constructs a poisoned compiler directly: the
    /// flag is set inside [`JitCompiler::compile_function_with_ext`] when the
    /// underlying cranelift finalize step panics. This hook exists because
    /// inducing that panic deterministically is not possible without ASLR
    /// luck (the relocation overflow is a runtime placement limitation).
    #[cfg(test)]
    pub(crate) fn poison_for_test(&mut self) {
        self.poisoned = true;
    }

    /// Plan + compile the head's LOCAL same-module native-call targets, returning
    /// `(native_map, owned_callees)`. Shared by the pure-local path
    /// (`ext_caller = false`) and the mixed cross-module-caller path
    /// (`ext_caller = true`, which tolerates head-level `CallExt`/`CallExtOnly` in
    /// the inlinability pre-scan -- those lower via the ext context, not inline).
    ///
    /// S3d policy v2 (the measured correction of the v1 ">=2 calls -> native-call"
    /// rule): INLINE-when-it-fits, native calls ONLY as the over-budget safety
    /// valve. A cheap pure pre-scan with an EMPTY native set decides: fits -> no
    /// natives (max inline); otherwise plan the `>=2`-call callees (`Call`) +
    /// native tail targets (`CallOnly`) as native, shrinking the inline pressure.
    /// Each native target is compiled into the shared `JITModule` FIRST (so its
    /// `FuncId` is stable + referenceable) and OWNED so its exact binding outlives
    /// the native code that calls in. A plan error (impure/recursive native target)
    /// propagates -- the head then stays interpreter-only.
    fn plan_local_natives(
        &mut self,
        module: &DreamModule,
        func_ir: &FunctionIr,
        instrs: &[Instruction],
        label_map: &HashMap<u32, &FunctionIr>,
        ext_view: &ExtView,
        code_load_epoch: Option<&Arc<dreamvm_interp::CodeLoadEpoch>>,
        ext_caller: bool,
    ) -> Result<(JitNativeCalleePlan, Vec<CompiledFunction>), JitError> {
        let mut native_plan = JitNativeCalleePlan::default();
        let mut owned_callees: Vec<CompiledFunction> = Vec::new();
        let lowering_policy = NativeLoweringPolicy::jit();

        let fully_inlinable = {
            let mut stack = vec![(func_ir.name.clone(), func_ir.arity)];
            let mut budget = lowering_policy.inline_budget;
            let empty = HashSet::new();
            region_inlinable(
                module,
                label_map,
                instrs,
                &mut stack,
                &mut budget,
                &empty,
                false,
                ext_caller,
                self.bif_table.as_ref(),
            )
            .is_ok()
        };
        if !fully_inlinable {
            let native_targets = plan_native_targets(
                module,
                label_map,
                instrs,
                (&func_ir.name, func_ir.arity),
                lowering_policy,
                self.bif_table.as_ref(),
            )
            .map_err(|name| JitError::UnsupportedOpcode { name })?;

            // Local tail calls (`CallOnly`) that stay in compiled code: same
            // native JIT->JIT ABI as the non-tail S3d targets, so they share
            // `native_map`. `emit_instrs` distinguishes by opcode (a `CallOnly`
            // in the set returns the callee status directly; a `Call` continues).
            let tail_targets = plan_tail_targets(
                module,
                label_map,
                instrs,
                (&func_ir.name, func_ir.arity),
                func_ir.entry.0,
                lowering_policy,
                self.bif_table.as_ref(),
            );

            // Union (a callee reached by BOTH a `Call` and a `CallOnly` in this
            // body is compiled once). Compile each target into the shared module
            // and own it so its exact binding outlives the code that calls in.
            let all_targets: HashSet<u32> = native_targets.union(&tail_targets).copied().collect();
            let ordered_targets = ordered_local_targets(instrs, &all_targets);
            for label_n in ordered_targets {
                let callee = *label_map.get(&label_n).ok_or(JitError::UnsupportedOpcode {
                    name: "Call-unresolved-callee",
                })?;
                // Local same-module callee trees are ext-FREE by admission, so
                // the ext-caller path is unreachable in this compile; a scratch
                // dispatch table stays empty (no slot is ever minted here).
                let mut local_scratch_dispatch = DispatchTable::default();
                let compiled = self.compile_function_with_ext_inner(
                    module,
                    callee.name.clone(),
                    callee.arity,
                    ext_view,
                    code_load_epoch,
                    &mut local_scratch_dispatch,
                )?;
                let context_ordinal = owned_callees.len();
                native_plan.edges.insert(
                    label_n,
                    NativeCalleeEdge {
                        identity: NativeFunctionIdentity::new(
                            callee.entry.0,
                            NativeFunctionRole::Entry,
                        ),
                        func_id: compiled.func_id,
                        context_ordinal,
                    },
                );
                native_plan
                    .bindings
                    .push(Arc::clone(&compiled.code_binding));
                owned_callees.push(compiled);
            }
        }
        Ok((native_plan, owned_callees))
    }

    /// Plan the NON-member native call-outs of a recursion SCC (a `Call` from a
    /// member body to a function OUTSIDE the SCC -- e.g. sieve's
    /// list-comprehension helper). Each such callee is compiled into the shared
    /// module and OWNED so its exact binding + code outlive the calling body;
    /// its `FuncId` is threaded to the recursion codegen through the returned map.
    ///
    /// Returns `Some((map, callees))` when every call-out target lowers to a
    /// SINGLE-SHOT native callee (returns `JITFRAME_OK` with its result in X0, or
    /// a deopt having made no observable progress -- never a mid-flight
    /// unwind/yield). A pure self / mutual recursion has no call-outs and yields
    /// `Some(empty)`. Returns `None` when a target cannot be so lowered, so the
    /// caller falls back to the leaf path (a bouncing self-call) rather than
    /// mis-lowering a callee that could yield mid-recursion.
    fn plan_recursion_call_outs(
        &mut self,
        module: &DreamModule,
        members: &[SccMember],
        ext_view: &ExtView,
        code_load_epoch: Option<&Arc<dreamvm_interp::CodeLoadEpoch>>,
    ) -> Result<Option<RecursionCallOutPlan>, JitError> {
        let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();

        // Collect the distinct non-member `Call` targets across all member bodies.
        let mut targets: Vec<u32> = Vec::new();
        for m in members {
            let (s, e) = function_instruction_range(module, &m.func_ir);
            for instr in &module.instructions[s..e] {
                if let Instruction::Call { label, .. } = instr
                    && !member_labels.contains(&label.0)
                    && !targets.contains(&label.0)
                {
                    targets.push(label.0);
                }
            }
        }

        let mut native_plan = JitNativeCalleePlan::default();
        let mut owned: Vec<CompiledFunction> = Vec::new();
        for label_n in targets {
            let Some(callee) = label_map.get(&label_n).copied() else {
                return Ok(None); // unresolved local target -> no recursion mode
            };
            // A general ext-calling call-out is NOT single-shot-safe, so it keeps
            // the whole SCC on the interpreter leaf path. A cross-module call
            // stages its arguments into the shared X registers, CLOBBERING the
            // caller's input arg register(s) before the call; on a callee deopt
            // (a cold-callee dispatch-slot trampoline, or a compiled callee's
            // heap shortfall) the call-out returns DEOPT and `compile_scc`
            // re-executes the `Call` in the interpreter -- which reads the
            // clobbered registers and passes WRONG arguments. This is the
            // `hexstr/1` -> `io_lib:format("~2.16.0b", [X])` silent miscompile (X0
            // came back as the format literal). `callee_is_single_shot` inspects
            // the callee, not the caller's re-execution, so guard it here.
            // Admitting a general ext-calling call-out natively needs the deopt
            // path to preserve the call-out's input args (A1 recursion-member
            // work); until then a cross-module call in a recursion body runs in
            // the interpreter -- the pre-slot behaviour for a cold callee.
            //
            // EXEMPT the specialised list-filter-rem shim: it fuses the whole
            // `[X || X <- L, X rem P =/= 0]` filter into ONE preflight-complete
            // native call that returns OK or a no-progress deopt without the
            // generic per-arg ext staging, so it cannot leave the caller's arg
            // registers clobbered (the same reason `callee_is_single_shot`
            // admits it).
            let (callee_start, callee_end) = function_instruction_range(module, callee);
            let callee_slice = &module.instructions[callee_start..callee_end];
            let is_filter_rem_shim =
                list_filter_rem_ne_zero_plan(callee, callee_slice, self.bif_table.as_ref())
                    .is_some();
            if !is_filter_rem_shim
                && callee_slice.iter().any(|i| {
                    matches!(
                        i,
                        Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                    )
                })
            {
                return Ok(None);
            }
            // A recursion call-out's remaining (ext-free) body compiles into the
            // shared module and is OWNED so its exact binding + code outlive the
            // calling SCC. It has no cross-module call (guarded above), so it
            // mints no dispatch slot -- a scratch table stays empty.
            let mut callout_scratch_dispatch = DispatchTable::default();
            let compiled = match self.compile_function_with_ext_inner(
                module,
                callee.name.clone(),
                callee.arity,
                ext_view,
                code_load_epoch,
                &mut callout_scratch_dispatch,
            ) {
                Ok(c) => c,
                Err(_) => return Ok(None), // callee not JIT-compilable -> fall back
            };
            if !callee_is_single_shot(module, callee, &compiled, self.bif_table.as_ref()) {
                return Ok(None);
            }
            let context_ordinal = owned.len();
            native_plan.edges.insert(
                label_n,
                NativeCalleeEdge {
                    identity: NativeFunctionIdentity::new(
                        callee.entry.0,
                        NativeFunctionRole::Entry,
                    ),
                    func_id: compiled.func_id,
                    context_ordinal,
                },
            );
            native_plan
                .bindings
                .push(Arc::clone(&compiled.code_binding));
            owned.push(compiled);
        }
        Ok(Some((native_plan, owned)))
    }
}

/// The resolved non-member native call-out targets of a recursion SCC
/// (`entry-label -> FuncId + exact context ordinal`) plus the owned compiled
/// callees whose bindings and code must outlive the calling body.
#[derive(Debug, Clone, Copy)]
struct NativeCalleeEdge {
    identity: NativeFunctionIdentity,
    func_id: FuncId,
    context_ordinal: usize,
}

type NativeMap = HashMap<u32, NativeCalleeEdge>;

/// JIT-only ownership paired with the backend-neutral local-call edges used by
/// lowering. Artifact planning consumes identities and ordinals only; it never
/// acquires a live binding or compiled-function owner.
#[derive(Default)]
struct JitNativeCalleePlan {
    edges: NativeMap,
    bindings: Vec<Arc<CodeBinding>>,
}

type RecursionCallOutPlan = (JitNativeCalleePlan, Vec<CompiledFunction>);

/// One value-only definition in the canonical per-module artifact graph.
///
/// `local_contexts` is the dense context-ordinal projection for direct local
/// callees. It names stable definition identities, never Cranelift `FuncId`s or
/// live JIT bindings. Catalog classification is deliberately separate from the
/// definition role: internal bodies and callable entries can share the same
/// symbol vocabulary without sharing link-retention policy.
///
/// `recipe` is the graph authority for later object emission. It records the
/// selected emission family and canonical SCC member/body relationships so an
/// object adapter never has to recover them from a role or rerun recursion
/// analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
enum ArtifactCallConvention {
    /// Use the target ISA's default calling convention (`main_sig(..., None)`).
    Standard,
    /// Use Cranelift's tail-call ABI (`main_sig(..., Some(CallConv::Tail))`).
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
enum ArtifactEmissionRecipe {
    Ordinary {
        entry_label: u32,
    },
    ListFilterRemNeZero {
        entry_label: u32,
        cost_pack: u64,
    },
    RecursionBody {
        members: Vec<u32>,
        selected_entry: u32,
        calling_convention: ArtifactCallConvention,
    },
    TailEntryWrapper {
        body: NativeFunctionIdentity,
    },
    FusedCall {
        members: Vec<u32>,
        selected_entry: u32,
    },
    FusedSharedBody {
        members: Vec<u32>,
    },
    FusedEntryWrapper {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    FusedTail {
        members: Vec<u32>,
        selected_entry: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactDefinitionPlan {
    identity: NativeFunctionIdentity,
    symbol: String,
    catalog_entry: bool,
    local_contexts: Vec<NativeFunctionIdentity>,
    recipe: ArtifactEmissionRecipe,
}

/// Exact persistent identity retained by a production artifact plan.
///
/// Digest-only construction exists solely for focused synthetic graph tests;
/// the variant does not exist in a non-test build.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ArtifactPlanKey {
    Persistent(Box<PersistentArtifactKey>),
    #[cfg(test)]
    TestDigest(ArtifactKeyDigest),
}

impl ArtifactPlanKey {
    fn digest(&self) -> ArtifactKeyDigest {
        match self {
            Self::Persistent(key) => key.digest(),
            #[cfg(test)]
            Self::TestDigest(digest) => *digest,
        }
    }
}

/// Why a module cannot produce a persistent artifact definition plan.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum ArtifactPlanError {
    /// The module has no complete raw BEAM representation to key.
    #[error("synthetic modules cannot produce persistent native artifacts")]
    SyntheticSource,
    /// The key names different complete BEAM bytes than the lowered module.
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch { module: [u8; 32], key: [u8; 32] },
}

/// Canonical closed native definition graph for one exact BEAM module.
///
/// The graph is build-time planning only. It contains no object backend,
/// manifest, runtime registration, executable pointer, or context layout. Its
/// fixed lowering policy is the persistent counterpart of the live JIT's
/// benchmark-tunable policy.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactModulePlan {
    artifact_key: ArtifactPlanKey,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    rejected_entries: BTreeSet<u32>,
}

/// Linkage selected by the private object-consumer adapter.
///
/// This is intentionally not persistent manifest or native-ABI vocabulary.
/// Catalog entries must remain externally referenceable by the catalog object;
/// implementation bodies remain object-local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactConsumerLinkage {
    CatalogEntry,
    InternalBody,
}

impl ArtifactConsumerLinkage {
    fn cranelift(self) -> Linkage {
        match self {
            Self::CatalogEntry => Linkage::Export,
            Self::InternalBody => Linkage::Local,
        }
    }
}

/// One deterministic context-table binding required by an artifact definition.
///
/// The ordinal is a portable value used while constructing that definition's
/// private code context. The Cranelift `FuncId` is resolved later inside one
/// emitter-owned arena and can never escape into this projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactLocalBinding {
    ordinal: u32,
    target: NativeFunctionIdentity,
}

/// Minimum value-only input consumed by an object-module adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactConsumerDefinition {
    identity: NativeFunctionIdentity,
    symbol: String,
    linkage: ArtifactConsumerLinkage,
    calling_convention: ArtifactCallConvention,
    local_bindings: Vec<ArtifactLocalBinding>,
    recipe: ArtifactEmissionRecipe,
}

/// Closed, deterministic object-consumer projection for one module artifact.
///
/// This remains private to the Cranelift adapter. It deliberately exposes no
/// JIT context layout, live address, backend identifier, or runtime ownership
/// as a durable AOT contract.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactConsumerPlan {
    artifact_key: ArtifactPlanKey,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactConsumerDefinition>,
    rejected_entries: BTreeSet<u32>,
}

/// A backend-local definition and its resolved context bindings.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct BoundArtifactDefinition {
    func_id: FuncId,
    signature: Signature,
    linkage: ArtifactConsumerLinkage,
    local_bindings: Vec<(u32, NativeFunctionIdentity, FuncId)>,
}

/// Cranelift identifiers owned only for the lifetime of one module emitter.
///
/// The arena declares the whole closed graph before resolving any edge. This
/// is the object-side equivalent of allocating SCC contexts before binding
/// them, without making a transient `FuncId` part of the artifact plan.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactModuleBindingArena {
    definitions: BTreeMap<NativeFunctionIdentity, BoundArtifactDefinition>,
    identities_by_func_id: BTreeMap<FuncId, NativeFunctionIdentity>,
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactConsumerError {
    #[error(
        "artifact definition map key {key:?} does not match stored definition identity {definition:?}"
    )]
    DefinitionIdentityMismatch {
        key: NativeFunctionIdentity,
        definition: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} has a non-canonical symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has too many local bindings")]
    TooManyLocalBindings { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} repeats local binding {target:?}")]
    DuplicateLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} references missing local binding {target:?}")]
    UnresolvedLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("Cranelift reused function id {func_id:?} for {first:?} and {second:?}")]
    DuplicateFunctionId {
        func_id: FuncId,
        first: NativeFunctionIdentity,
        second: NativeFunctionIdentity,
    },
    #[error("artifact binding arena does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("completed CLIF for {definition:?} does not have a module-local function identity")]
    UnsupportedDefinitionName { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} has function identity u{namespace}:{index}, expected u0:{expected}"
    )]
    DefinitionNameMismatch {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
        expected: u32,
    },
    #[error("completed CLIF for {definition:?} has the wrong native entry signature")]
    DefinitionSignatureMismatch { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} imports unsupported user namespace {namespace} index {index}"
    )]
    UnsupportedUserNamespace {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
    },
    #[error("completed CLIF for {definition:?} has invalid user-name reference {name_reference}")]
    InvalidUserNameReference {
        definition: NativeFunctionIdentity,
        name_reference: u32,
    },
    #[error(
        "completed CLIF for {definition:?} imports unknown module function id {function_index}"
    )]
    UnknownFunctionImport {
        definition: NativeFunctionIdentity,
        function_index: u32,
    },
    #[error("completed CLIF for {definition:?} imports unbound local function {target:?}")]
    UnboundLocalImport {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports {target:?} with the wrong signature")]
    LocalImportSignatureMismatch {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "completed CLIF for {definition:?} imports {import} with an invalid signature reference"
    )]
    InvalidImportSignature {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error(
        "completed CLIF for {definition:?} has invalid local relocation metadata for {target:?}"
    )]
    InvalidLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports non-allowlisted libcall {libcall}")]
    UnsupportedLibCall {
        definition: NativeFunctionIdentity,
        libcall: LibCall,
    },
    #[error("completed CLIF for {definition:?} imports unsupported symbol {import}")]
    UnsupportedSymbolImport {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlan {
    fn new(
        module: &DreamModule,
        key: &PersistentArtifactKey,
        bif_table: &BifTable,
    ) -> Result<Self, ArtifactPlanError> {
        match module.metadata.source_identity {
            dreamvm_ir::BeamSourceIdentity::Synthetic => {
                return Err(ArtifactPlanError::SyntheticSource);
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(module_source)
                if module_source != key.beam() =>
            {
                return Err(ArtifactPlanError::SourceMismatch {
                    module: module_source.into_bytes(),
                    key: key.beam().into_bytes(),
                });
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(_) => {}
        }
        let roots = module.functions.iter().map(|function| function.entry.0);
        Ok(Self::build(
            module,
            ArtifactPlanKey::Persistent(Box::new(key.clone())),
            bif_table,
            roots,
        ))
    }

    #[cfg(test)]
    fn from_roots(
        module: &DreamModule,
        artifact: ArtifactKeyDigest,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        Self::build(
            module,
            ArtifactPlanKey::TestDigest(artifact),
            bif_table,
            roots,
        )
    }

    fn build(
        module: &DreamModule,
        artifact_key: ArtifactPlanKey,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        let artifact = artifact_key.digest();
        let mut planner = ArtifactModulePlanner {
            module,
            artifact,
            bif_table,
            definitions: BTreeMap::new(),
            rejected_entries: BTreeSet::new(),
            visiting_entries: BTreeSet::new(),
            catalog_identities: BTreeMap::new(),
        };
        let canonical_roots: BTreeSet<u32> = roots.into_iter().collect();
        for root in canonical_roots {
            planner.plan_entry(root);
        }
        planner.validate_contexts();
        Self {
            artifact_key,
            definitions: planner.definitions,
            rejected_entries: planner.rejected_entries,
        }
    }
}

impl ArtifactEmissionRecipe {
    fn calling_convention(&self) -> ArtifactCallConvention {
        match self {
            Self::RecursionBody {
                calling_convention, ..
            } => *calling_convention,
            Self::Ordinary { .. }
            | Self::ListFilterRemNeZero { .. }
            | Self::TailEntryWrapper { .. }
            | Self::FusedCall { .. }
            | Self::FusedSharedBody { .. }
            | Self::FusedEntryWrapper { .. }
            | Self::FusedTail { .. } => ArtifactCallConvention::Standard,
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactConsumerPlan {
    fn from_plan(plan: &ArtifactModulePlan) -> Result<Self, ArtifactConsumerError> {
        let artifact = plan.artifact_key.digest();
        let mut definitions = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            if definition.identity != identity {
                return Err(ArtifactConsumerError::DefinitionIdentityMismatch {
                    key: identity,
                    definition: definition.identity,
                });
            }
            let canonical_symbol = ArtifactFunctionSymbol::new(artifact, identity).linker_name();
            if definition.symbol != canonical_symbol {
                return Err(ArtifactConsumerError::NonCanonicalSymbol {
                    definition: identity,
                });
            }

            let mut seen_targets = BTreeSet::new();
            let mut local_bindings = Vec::with_capacity(definition.local_contexts.len());
            for (index, &target) in definition.local_contexts.iter().enumerate() {
                if !plan.definitions.contains_key(&target) {
                    return Err(ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                if !seen_targets.insert(target) {
                    return Err(ArtifactConsumerError::DuplicateLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                let ordinal = u32::try_from(index).map_err(|_| {
                    ArtifactConsumerError::TooManyLocalBindings {
                        definition: identity,
                    }
                })?;
                local_bindings.push(ArtifactLocalBinding { ordinal, target });
            }

            definitions.insert(
                identity,
                ArtifactConsumerDefinition {
                    identity,
                    symbol: canonical_symbol,
                    linkage: if definition.catalog_entry {
                        ArtifactConsumerLinkage::CatalogEntry
                    } else {
                        ArtifactConsumerLinkage::InternalBody
                    },
                    calling_convention: definition.recipe.calling_convention(),
                    local_bindings,
                    recipe: definition.recipe.clone(),
                },
            );
        }

        Ok(Self {
            artifact_key: plan.artifact_key.clone(),
            definitions,
            rejected_entries: plan.rejected_entries.clone(),
        })
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactModuleBindingArena {
    /// Declare the complete graph, then resolve every context-table edge.
    ///
    /// A declaration error can leave `module_backend` partially populated, so
    /// callers must discard that backend instead of trying to emit a subset.
    fn declare(
        module_backend: &mut impl Module,
        plan: &ArtifactConsumerPlan,
    ) -> Result<Self, ArtifactConsumerError> {
        let mut definitions = BTreeMap::new();
        let mut identities_by_func_id = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            let call_conv = match definition.calling_convention {
                ArtifactCallConvention::Standard => None,
                ArtifactCallConvention::Tail => Some(CallConv::Tail),
            };
            let linkage = definition.linkage.cranelift();
            let func_id =
                declare_native_function(module_backend, &definition.symbol, linkage, call_conv)?;
            if let Some(first) = identities_by_func_id.insert(func_id, identity) {
                return Err(ArtifactConsumerError::DuplicateFunctionId {
                    func_id,
                    first,
                    second: identity,
                });
            }
            definitions.insert(
                identity,
                BoundArtifactDefinition {
                    func_id,
                    signature: main_sig(module_backend, call_conv),
                    linkage: definition.linkage,
                    local_bindings: Vec::with_capacity(definition.local_bindings.len()),
                },
            );
        }

        for (&identity, definition) in &plan.definitions {
            let mut resolved = Vec::with_capacity(definition.local_bindings.len());
            for binding in &definition.local_bindings {
                let target = definitions.get(&binding.target).ok_or(
                    ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target: binding.target,
                    },
                )?;
                resolved.push((binding.ordinal, binding.target, target.func_id));
            }
            definitions
                .get_mut(&identity)
                .expect("all definitions were declared above")
                .local_bindings = resolved;
        }

        Ok(Self {
            definitions,
            identities_by_func_id,
        })
    }

    /// Reject every completed-CLIF import outside the closed local graph.
    ///
    /// Runtime helpers are table-loaded `call_indirect` operations and
    /// therefore do not appear here. The initial object consumer has an empty
    /// libcall allowlist: any backend libcall or other symbol class fails
    /// closed until it is deliberately reviewed and represented in a manifest.
    fn validate_completed_clif(
        &self,
        definition: NativeFunctionIdentity,
        function: &Function,
    ) -> Result<(), ArtifactConsumerError> {
        let bound = self
            .definitions
            .get(&definition)
            .ok_or(ArtifactConsumerError::UnknownDefinition { definition })?;

        let Some(name) = function.name.get_user() else {
            return Err(ArtifactConsumerError::UnsupportedDefinitionName { definition });
        };
        if name.namespace != 0 || name.index != bound.func_id.as_u32() {
            return Err(ArtifactConsumerError::DefinitionNameMismatch {
                definition,
                namespace: name.namespace,
                index: name.index,
                expected: bound.func_id.as_u32(),
            });
        }
        if function.signature != bound.signature {
            return Err(ArtifactConsumerError::DefinitionSignatureMismatch { definition });
        }

        for external in function.dfg.ext_funcs.values() {
            match &external.name {
                ExternalName::User(name_ref) => {
                    let name = function.params.user_named_funcs().get(*name_ref).ok_or(
                        ArtifactConsumerError::InvalidUserNameReference {
                            definition,
                            name_reference: name_ref.as_u32(),
                        },
                    )?;
                    if name.namespace != 0 {
                        return Err(ArtifactConsumerError::UnsupportedUserNamespace {
                            definition,
                            namespace: name.namespace,
                            index: name.index,
                        });
                    }
                    let func_id = FuncId::from_u32(name.index);
                    let target = self.identities_by_func_id.get(&func_id).copied().ok_or(
                        ArtifactConsumerError::UnknownFunctionImport {
                            definition,
                            function_index: name.index,
                        },
                    )?;
                    if !bound
                        .local_bindings
                        .iter()
                        .any(|(_, candidate, _)| *candidate == target)
                    {
                        return Err(ArtifactConsumerError::UnboundLocalImport {
                            definition,
                            target,
                        });
                    }
                    let target_definition = &self.definitions[&target];
                    let import_signature = function
                        .dfg
                        .signatures
                        .get(external.signature)
                        .ok_or_else(|| ArtifactConsumerError::InvalidImportSignature {
                            definition,
                            import: format!("u{}:{}", name.namespace, name.index),
                        })?;
                    if import_signature != &target_definition.signature {
                        return Err(ArtifactConsumerError::LocalImportSignatureMismatch {
                            definition,
                            target,
                        });
                    }
                    if external.patchable
                        || external.colocated != target_definition.linkage.cranelift().is_final()
                    {
                        return Err(ArtifactConsumerError::InvalidLocalRelocation {
                            definition,
                            target,
                        });
                    }
                }
                ExternalName::LibCall(libcall) => {
                    return Err(ArtifactConsumerError::UnsupportedLibCall {
                        definition,
                        libcall: *libcall,
                    });
                }
                ExternalName::TestCase(_) | ExternalName::KnownSymbol(_) => {
                    return Err(ArtifactConsumerError::UnsupportedSymbolImport {
                        definition,
                        import: external.name.display(Some(&function.params)).to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// One deterministic, self-describing artifact for an exact BEAM module.
///
/// Object bytes and manifest are produced together from the same closed plan,
/// lowering inventory, and final ELF inspection. Neither half is accepted as
/// an independent proof of the other.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct StaticModuleArtifact {
    object: Vec<u8>,
    manifest: ArtifactManifest,
}

impl StaticModuleArtifact {
    /// Exact relocatable object bytes validated by [`Self::manifest`].
    pub fn object(&self) -> &[u8] {
        &self.object
    }

    /// Complete manifest derived from the same plan and final ELF inspection.
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }

    /// Consume the product without separating either half during emission.
    pub fn into_parts(self) -> (Vec<u8>, ArtifactManifest) {
        (self.object, self.manifest)
    }
}

/// Opaque failure from exact static module emission.
///
/// The display text preserves the precise planning, consumer, lowering,
/// object, or manifest rejection. Internal plan and backend types remain
/// private so generated-project assembly depends only on this narrow
/// production boundary.
#[derive(Debug)]
pub struct StaticArtifactEmissionError {
    inner: StaticArtifactEmissionErrorInner,
}

#[derive(Debug, thiserror::Error)]
enum StaticArtifactEmissionErrorInner {
    #[error("artifact planning failed: {0}")]
    Plan(#[from] ArtifactPlanError),
    #[error("artifact consumer projection failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact object emission failed: {0}")]
    Object(#[from] ArtifactObjectError),
}

impl std::fmt::Display for StaticArtifactEmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(formatter)
    }
}

impl std::error::Error for StaticArtifactEmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.inner)
    }
}

impl From<StaticArtifactEmissionErrorInner> for StaticArtifactEmissionError {
    fn from(inner: StaticArtifactEmissionErrorInner) -> Self {
        Self { inner }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectedArtifactDefinition {
    code_size: u64,
    materials: Vec<ArtifactMaterial>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectedArtifactObject {
    definitions: BTreeMap<NativeFunctionIdentity, InspectedArtifactDefinition>,
    relocations: Vec<ArtifactRelocation>,
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactObjectError {
    #[error("synthetic digest-only plans cannot emit persistent objects")]
    NonPersistentPlan,
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch,
    #[error("artifact consumer digest does not match the complete persistent key")]
    ArtifactIdentityMismatch,
    #[error("artifact compiler identity is not the accepted Cranelift {expected} baseline")]
    UnsupportedCompiler { expected: &'static str },
    #[error("artifact code-generation policy is not the initial static-object policy")]
    UnsupportedCodegenPolicy,
    #[error(transparent)]
    UnsupportedTarget(#[from] UnsupportedTarget),
    #[error("artifact consumer does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} does not have a canonical linker symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has an incompatible recipe: {reason}")]
    IncompatibleRecipe {
        definition: NativeFunctionIdentity,
        reason: &'static str,
    },
    #[error("artifact recipe for {definition:?} names missing entry label {entry_label}")]
    MissingRecipeEntry {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact definition {definition:?} repeats local entry binding {entry_label}")]
    DuplicateLocalEntryBinding {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact object backend configuration failed: {0}")]
    BackendConfiguration(String),
    #[error("artifact target lookup failed: {0}")]
    TargetLookup(#[from] cranelift_codegen::isa::LookupError),
    #[error("artifact ISA construction failed: {0}")]
    Isa(#[from] cranelift_codegen::CodegenError),
    #[error("artifact consumer binding failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact lowering failed: {0}")]
    Lowering(#[from] JitError),
    #[error(
        "artifact definition {definition:?} material ordinal {ordinal} cannot be serialized: {source}"
    )]
    MaterialSerialization {
        definition: NativeFunctionIdentity,
        ordinal: usize,
        #[source]
        source: ArtifactMaterialEncodingError,
    },
    #[error("artifact definition {definition:?} has too many runtime materials")]
    TooManyMaterials { definition: NativeFunctionIdentity },
    #[error("artifact object module failed: {0}")]
    Module(#[from] cranelift_module::ModuleError),
    #[error("artifact object write failed: {0}")]
    Write(#[from] object::write::Error),
    #[error("artifact object inspection failed: {0}")]
    Read(#[from] object::Error),
    #[error("artifact object has incompatible normalized fields: {actual}")]
    IncompatibleObject { actual: String },
    #[error("artifact object does not define exact symbol {symbol}")]
    MissingDefinition { symbol: String },
    #[error("artifact object symbol {symbol} has incompatible definition or linkage")]
    IncompatibleDefinition { symbol: String },
    #[error("artifact object defines unexpected text symbol {symbol}")]
    UnexpectedTextDefinition { symbol: String },
    #[error("artifact object does not define exact material symbol {symbol}")]
    MissingMaterial { symbol: String },
    #[error("artifact object material symbol {symbol} has incompatible bytes or linkage")]
    IncompatibleMaterial { symbol: String },
    #[error("artifact object defines unexpected material symbol {symbol}")]
    UnexpectedMaterial { symbol: String },
    #[error("artifact object contains undefined symbol {symbol}")]
    UndefinedSymbol { symbol: String },
    #[error("artifact object contains relocation in unknown definition section {section}")]
    UnknownRelocationSource { section: String },
    #[error(
        "artifact object definition {definition:?} contains relocation to unsupported target {target}"
    )]
    UnsupportedRelocationTarget {
        definition: NativeFunctionIdentity,
        target: String,
    },
    #[error(
        "artifact object definition {definition:?} relocates to unbound local target {target:?}"
    )]
    UnboundLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "artifact object definition {definition:?} has incompatible relocation to {target:?}: {actual}"
    )]
    IncompatibleLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
        actual: String,
    },
    #[error("artifact manifest construction failed: {0}")]
    Manifest(#[from] ArtifactManifestError),
}

fn baseline_object_module(
    key: &PersistentArtifactKey,
) -> Result<ObjectModule, ArtifactObjectError> {
    let dimensions = key.dimensions();
    dimensions.target.support()?;
    if dimensions.compiler.backend != "cranelift"
        || dimensions.compiler.version != cranelift_object::VERSION
        || !dimensions.compiler.shared_flags.is_empty()
    {
        return Err(ArtifactObjectError::UnsupportedCompiler {
            expected: cranelift_object::VERSION,
        });
    }
    if dimensions.codegen != CodegenPolicy::initial_static_object() {
        return Err(ArtifactObjectError::UnsupportedCodegenPolicy);
    }

    let mut flags = settings::builder();
    for (name, value) in [
        ("opt_level", "speed"),
        ("is_pic", "true"),
        ("use_colocated_libcalls", "false"),
        ("preserve_frame_pointers", "true"),
        ("unwind_info", "false"),
    ] {
        flags.set(name, value).map_err(|error| {
            ArtifactObjectError::BackendConfiguration(format!("{name}={value}: {error}"))
        })?;
    }
    let isa = cranelift_codegen::isa::lookup_by_name(&dimensions.target.triple)?
        .finish(settings::Flags::new(flags))?;
    if isa.default_call_conv() != CallConv::SystemV {
        return Err(ArtifactObjectError::BackendConfiguration(format!(
            "target default call convention is {:?}, expected system_v",
            isa.default_call_conv()
        )));
    }

    let object_name = format!("dreamvm-{}.o", key.digest());
    let mut builder = ObjectBuilder::new(isa, object_name, default_libcall_names())?;
    builder.per_function_section(true);
    Ok(ObjectModule::new(builder))
}

type SerializedArtifactInventory =
    BTreeMap<NativeFunctionIdentity, Vec<SerializedArtifactMaterial>>;

fn define_artifact_materials(
    object_module: &mut ObjectModule,
    artifact: ArtifactKeyDigest,
    definition: NativeFunctionIdentity,
    materials: &[SerializedArtifactMaterial],
) -> Result<(), ArtifactObjectError> {
    for (ordinal, material) in materials.iter().enumerate() {
        let ordinal = u32::try_from(ordinal)
            .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
        let symbol = material
            .identity()
            .linker_name(artifact, definition, ordinal);
        let data_id = object_module.declare_data(&symbol, Linkage::Export, false, false)?;
        let mut description = DataDescription::new();
        description.define(material.bytes().to_vec().into_boxed_slice());
        description.set_align(1);
        object_module.define_data(data_id, &description)?;
    }
    Ok(())
}

fn inspect_artifact_module_object(
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    expected_materials: &SerializedArtifactInventory,
) -> Result<InspectedArtifactObject, ArtifactObjectError> {
    let file = object::File::parse(bytes)?;
    if file.format() != object::BinaryFormat::Elf
        || file.architecture() != object::Architecture::X86_64
        || !file.is_little_endian()
        || !file.is_64()
        || file.kind() != object::ObjectKind::Relocatable
    {
        return Err(ArtifactObjectError::IncompatibleObject {
            actual: format!(
                "{:?}/{:?}/{:?}/{}-bit/{:?}",
                file.format(),
                file.architecture(),
                file.endianness(),
                if file.is_64() { 64 } else { 32 },
                file.kind()
            ),
        });
    }

    let expected_symbols: BTreeMap<&str, &ArtifactConsumerDefinition> = plan
        .definitions
        .values()
        .map(|definition| (definition.symbol.as_str(), definition))
        .collect();
    let artifact = plan.artifact_key.digest();
    let expected_material_symbols = expected_materials
        .iter()
        .flat_map(|(&definition, materials)| {
            materials
                .iter()
                .enumerate()
                .map(move |(ordinal, material)| {
                    material.identity().linker_name(
                        artifact,
                        definition,
                        u32::try_from(ordinal).expect("serialized material ordinal fits u32"),
                    )
                })
        })
        .collect::<BTreeSet<_>>();
    let mut definitions_by_symbol = HashMap::<SymbolIndex, NativeFunctionIdentity>::new();
    let mut definitions_by_section =
        HashMap::<SectionIndex, (NativeFunctionIdentity, u64, u64)>::new();
    let mut definitions = BTreeMap::new();

    for symbol in file.symbols() {
        let name = symbol.name()?;
        if symbol.is_undefined() && !name.is_empty() {
            return Err(ArtifactObjectError::UndefinedSymbol {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Text
            && symbol.is_definition()
            && !expected_symbols.contains_key(name)
        {
            return Err(ArtifactObjectError::UnexpectedTextDefinition {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Data
            && symbol.is_definition()
            && name.starts_with("dream_aot_m")
            && !expected_material_symbols.contains(name)
        {
            return Err(ArtifactObjectError::UnexpectedMaterial {
                symbol: name.to_owned(),
            });
        }
    }

    for definition in plan.definitions.values() {
        let symbol = file.symbol_by_name(&definition.symbol).ok_or_else(|| {
            ArtifactObjectError::MissingDefinition {
                symbol: definition.symbol.clone(),
            }
        })?;
        let expected_linkage = match definition.linkage {
            ArtifactConsumerLinkage::CatalogEntry => {
                symbol.scope() == SymbolScope::Dynamic && symbol.is_global()
            }
            ArtifactConsumerLinkage::InternalBody => {
                symbol.scope() == SymbolScope::Compilation && symbol.is_local()
            }
        };
        let text_section = symbol
            .section_index()
            .map(|index| file.section_by_index(index))
            .transpose()?;
        if !symbol.is_definition()
            || symbol.kind() != SymbolKind::Text
            || symbol.is_weak()
            || symbol.size() == 0
            || !expected_linkage
            || text_section.is_none_or(|section| section.kind() != SectionKind::Text)
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        let section = symbol
            .section_index()
            .expect("a validated text definition has a section");
        if definitions_by_section
            .insert(
                section,
                (definition.identity, symbol.address(), symbol.size()),
            )
            .is_some()
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        definitions_by_symbol.insert(symbol.index(), definition.identity);
        definitions.insert(
            definition.identity,
            InspectedArtifactDefinition {
                code_size: symbol.size(),
                materials: Vec::new(),
            },
        );
    }

    for (&definition, materials) in expected_materials {
        let inspected_definition = definitions
            .get_mut(&definition)
            .ok_or(ArtifactObjectError::UnknownDefinition { definition })?;
        for (ordinal, material) in materials.iter().enumerate() {
            let ordinal = u32::try_from(ordinal)
                .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
            let name = material
                .identity()
                .linker_name(artifact, definition, ordinal);
            let symbol =
                file.symbol_by_name(&name)
                    .ok_or_else(|| ArtifactObjectError::MissingMaterial {
                        symbol: name.clone(),
                    })?;
            let section = symbol
                .section_index()
                .map(|index| file.section_by_index(index))
                .transpose()?;
            if !symbol.is_definition()
                || symbol.kind() != SymbolKind::Data
                || symbol.is_weak()
                || !symbol.is_global()
                || symbol.scope() != SymbolScope::Dynamic
                || symbol.size() != material.bytes().len() as u64
                || section
                    .as_ref()
                    .is_none_or(|section| section.kind() != SectionKind::ReadOnlyData)
            {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let section = section.expect("validated material has a data section");
            let offset = symbol
                .address()
                .checked_sub(section.address())
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            let size = usize::try_from(symbol.size()).map_err(|_| {
                ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                }
            })?;
            let actual = section
                .data()?
                .get(offset..offset.saturating_add(size))
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            if actual != material.bytes() {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let identity = ArtifactMaterial::from_bytes(material.kind(), actual);
            identity.validate_bytes(actual)?;
            inspected_definition.materials.push(identity);
        }
    }

    let mut relocations = Vec::new();
    for section in file.sections() {
        let section_name = section.name()?.to_owned();
        for (section_offset, relocation) in section.relocations() {
            let Some(&(definition_identity, definition_address, definition_size)) =
                definitions_by_section.get(&section.index())
            else {
                return Err(ArtifactObjectError::UnknownRelocationSource {
                    section: section_name,
                });
            };
            let definition_end = definition_address.checked_add(definition_size).ok_or(
                ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                },
            )?;
            if section_offset < definition_address || section_offset >= definition_end {
                return Err(ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                });
            }
            let RelocationTarget::Symbol(target_index) = relocation.target() else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{:?}", relocation.kind(), relocation.target()),
                });
            };
            let target = file.symbol_by_index(target_index)?;
            let target_name = target.name()?;
            let Some(&target_identity) = definitions_by_symbol.get(&target_index) else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{target_name}", relocation.kind()),
                });
            };
            let definition = &plan.definitions[&definition_identity];
            if !definition
                .local_bindings
                .iter()
                .any(|binding| binding.target == target_identity)
            {
                return Err(ArtifactObjectError::UnboundLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                });
            }

            if relocation.kind() != RelocationKind::PltRelative
                || relocation.encoding() != RelocationEncoding::X86Branch
                || relocation.size() != 32
                || relocation.addend() != -4
                || relocation.has_implicit_addend()
            {
                return Err(ArtifactObjectError::IncompatibleLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                    actual: format!(
                        "{:?}/{:?}/{}-bit/addend={}/implicit={}",
                        relocation.kind(),
                        relocation.encoding(),
                        relocation.size(),
                        relocation.addend(),
                        relocation.has_implicit_addend()
                    ),
                });
            }
            relocations.push(ArtifactRelocation::new(
                definition_identity,
                section_offset - definition_address,
                target_identity,
                ArtifactRelocationKind::PltRelative,
                ManifestRelocationEncoding::X86Branch,
                32,
                -4,
            ));
        }
    }
    relocations.sort_unstable();
    Ok(InspectedArtifactObject {
        definitions,
        relocations,
    })
}

fn artifact_native_map(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    excluded: &BTreeSet<NativeFunctionIdentity>,
) -> Result<NativeMap, ArtifactObjectError> {
    let mut native_map = NativeMap::new();
    for &(ordinal, identity, func_id) in &bound.local_bindings {
        if excluded.contains(&identity) {
            continue;
        }
        let entry_label = identity.entry_label();
        if native_map
            .insert(
                entry_label,
                NativeCalleeEdge {
                    identity,
                    func_id,
                    context_ordinal: ordinal as usize,
                },
            )
            .is_some()
        {
            return Err(ArtifactObjectError::DuplicateLocalEntryBinding {
                definition,
                entry_label,
            });
        }
    }
    Ok(native_map)
}

fn artifact_recipe_members(
    definition: NativeFunctionIdentity,
    member_labels: &[u32],
    cache_guarded_x_operands: bool,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
) -> Result<Vec<SccMember>, ArtifactObjectError> {
    if member_labels.is_empty()
        || member_labels.len() > RECURSION_SCC_MAX
        || !member_labels.windows(2).all(|pair| pair[0] < pair[1])
    {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "SCC members are not a nonempty canonical label set",
        });
    }

    let mut functions = Vec::with_capacity(member_labels.len());
    for &entry_label in member_labels {
        let function = label_map.get(&entry_label).copied().ok_or(
            ArtifactObjectError::MissingRecipeEntry {
                definition,
                entry_label,
            },
        )?;
        functions.push(function);
    }
    let member_set: HashSet<(u32, u32)> = functions
        .iter()
        .map(|function| (function.entry.0, function.arity))
        .collect();

    functions
        .into_iter()
        .map(|function| {
            let (start, end) = function_instruction_range(module, function);
            let y_depth = recursion_admit(&module.instructions[start..end], &member_set, bif_table)
                .map_err(|name| JitError::UnsupportedOpcode { name })?;
            Ok(SccMember {
                func_ir: function.clone(),
                y_depth,
                cache_guarded_x_operands,
            })
        })
        .collect::<Result<Vec<_>, JitError>>()
        .map_err(ArtifactObjectError::Lowering)
}

fn artifact_bound_local(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<(u32, FuncId), ArtifactObjectError> {
    bound
        .local_bindings
        .iter()
        .find_map(|&(ordinal, candidate, func_id)| {
            (candidate == target).then_some((ordinal, func_id))
        })
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "recipe target is not an exact local binding",
        })
}

fn artifact_wrapper_target(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<FuncId, ArtifactObjectError> {
    let [(ordinal, candidate, func_id)] = bound.local_bindings.as_slice() else {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper does not have exactly one local binding",
        });
    };
    if *ordinal != 0 || *candidate != target {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper binding does not match its recipe target",
        });
    }
    Ok(*func_id)
}

fn artifact_member_index(
    definition: NativeFunctionIdentity,
    members: &[SccMember],
    selected_entry: u32,
) -> Result<usize, ArtifactObjectError> {
    members
        .iter()
        .position(|member| member.func_ir.entry.0 == selected_entry)
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "selected entry is not an SCC recipe member",
        })
}

#[allow(clippy::too_many_lines)]
fn lower_artifact_definition(
    object_module: &mut ObjectModule,
    arena: &ArtifactModuleBindingArena,
    definition_identity: NativeFunctionIdentity,
    definition: &ArtifactConsumerDefinition,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
) -> Result<(Context, MaterializationStore), ArtifactObjectError> {
    let bound = arena.definitions.get(&definition_identity).ok_or(
        ArtifactObjectError::UnknownDefinition {
            definition: definition_identity,
        },
    )?;
    let empty_ext = ExtCallCtx::default();
    let standard = definition.calling_convention == ArtifactCallConvention::Standard;

    match &definition.recipe {
        ArtifactEmissionRecipe::Ordinary { entry_label } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "ordinary identity or calling convention does not match",
                });
            }
            let function = label_map.get(entry_label).copied().ok_or(
                ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                },
            )?;
            let (start, end) = function_instruction_range(module, function);
            let instructions = &module.instructions[start..end];
            let y_depth =
                leaf_y_depth(instructions).map_err(|name| JitError::UnsupportedOpcode { name })?;
            let source_ips: Vec<usize> = (start..end).collect();
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                object_module,
                module,
                function,
                instructions,
                &native_map,
                &empty_ext,
                None,
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
                || !bound.local_bindings.is_empty()
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "list-filter identity, convention, or bindings do not match",
                });
            }
            if !label_map.contains_key(entry_label) {
                return Err(ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                });
            }
            Ok((
                lower_list_filter_rem_ne_zero(
                    object_module,
                    bound.func_id,
                    ListFilterRemNeZeroPlan {
                        cost_pack: *cost_pack,
                    },
                ),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            if definition.calling_convention != *calling_convention {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion recipe and declaration conventions differ",
                });
            }
            let tail = *calling_convention == ArtifactCallConvention::Tail;
            let expected_role = if tail {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            if definition_identity != NativeFunctionIdentity::new(*selected_entry, expected_role) {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion body identity does not match its selected entry",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                tail,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let member_identities: BTreeSet<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role))
                .collect();
            let native_map = artifact_native_map(definition_identity, bound, &member_identities)?;
            let mut member_map = HashMap::new();
            for member in &members {
                let target = NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role);
                let (ordinal, func_id) = artifact_bound_local(definition_identity, bound, target)?;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, ordinal as usize),
                );
            }
            let member = &members[selected];
            let (start, end) = function_instruction_range(module, &member.func_ir);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: start,
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: tail,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let (state, context) = lower_body(
                object_module,
                module,
                &member.func_ir,
                &module.instructions[start..end],
                &native_map,
                &empty_ext,
                Some(rec),
                &member.y_depth,
                bound.func_id,
                bif_table,
                tail.then_some(CallConv::Tail),
                None,
                false,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::TailEntryWrapper { body } => {
            if definition_identity.role() != NativeFunctionRole::TailEntry
                || definition_identity.entry_label() != body.entry_label()
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "tail wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_main_wrapper(object_module, bound.func_id, body_id),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedCall)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-call identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-call recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_entry_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                object_module,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedSharedBody { members } => {
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let expected = NativeFunctionIdentity::new(
                members[0].func_ir.entry.0,
                NativeFunctionRole::FusedBody,
            );
            if definition_identity != expected || !standard {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "shared fused-body identity or convention does not match",
                });
            }
            let entry_labels: Vec<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let fused_labels: HashSet<u32> = entry_labels.iter().copied().collect();
            let member_map = members
                .iter()
                .enumerate()
                .map(|(member_index, member)| {
                    (
                        member.func_ir.entry.0,
                        (bound.func_id, member.func_ir.arity, member_index),
                    )
                })
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_shared_body_inputs(module, &members);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: members[0].cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(entry_labels),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                object_module,
                module,
                &members[0].func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::FusedEntry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused entry-wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_entry_label_wrapper(object_module, bound.func_id, body_id, *entry_label),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedTail)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-tail identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                true,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-tail recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let (instructions, source_ips, y_depth) =
                fused_tail_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(fused_labels),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                object_module,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
            )?;
            Ok((context, state.materials))
        }
    }
}

fn artifact_abi_requirements() -> ArtifactAbiRequirements {
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: NATIVE_ABI_VERSION,
        minimum_layout,
    };
    ArtifactAbiRequirements::new(
        requirement(
            AbiKind::RUNTIME_CTX,
            AbiLayout::of::<crate::context::JitRuntimeCtx>(),
        ),
        requirement(
            AbiKind::CODE_CTX,
            AbiLayout::of::<crate::context::JitCodeCtx>(),
        ),
        requirement(
            AbiKind::NATIVE_FRAME,
            AbiLayout::of::<crate::frame::JitFrame>(),
        ),
        HELPER_CATALOG_VERSION,
        u32::try_from(NativeHelper::COUNT).expect("native helper count fits its ABI field"),
    )
}

fn artifact_manifest_from_inspection(
    key: &PersistentArtifactKey,
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    inspected: &InspectedArtifactObject,
) -> Result<ArtifactManifest, ArtifactObjectError> {
    let definitions = plan
        .definitions
        .values()
        .map(|definition| {
            let inspected = inspected.definitions.get(&definition.identity).ok_or(
                ArtifactObjectError::UnknownDefinition {
                    definition: definition.identity,
                },
            )?;
            let linkage = match definition.linkage {
                ArtifactConsumerLinkage::CatalogEntry => ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactConsumerLinkage::InternalBody => ArtifactDefinitionLinkage::InternalBody,
            };
            let calling_convention = match definition.calling_convention {
                ArtifactCallConvention::Standard => ManifestCallConvention::SystemV,
                ArtifactCallConvention::Tail => ManifestCallConvention::Tail,
            };
            Ok(ArtifactDefinition::new(
                definition.identity,
                linkage,
                calling_convention,
                inspected.code_size,
                definition
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect(),
                inspected.materials.clone(),
            ))
        })
        .collect::<Result<Vec<_>, ArtifactObjectError>>()?;
    let manifest = ArtifactManifest::try_new(
        key.clone(),
        ArtifactObjectIdentity::from_bytes(bytes),
        artifact_abi_requirements(),
        definitions,
        plan.rejected_entries.iter().copied().collect(),
        inspected.relocations.clone(),
    )?;
    manifest.validate_object(bytes)?;
    Ok(manifest)
}

/// Emit one baseline object and complete manifest for a closed module plan.
///
/// This consumes the canonical recipe and consumer binding projection. It does
/// not rerun graph planning, select a subset, introduce JIT namespaces, or
/// accept a lowering inventory that cannot be represented exactly.
#[cfg_attr(not(test), allow(dead_code))]
fn emit_artifact_module_product(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    #[cfg(not(test))]
    let ArtifactPlanKey::Persistent(key) = &plan.artifact_key;
    #[cfg(test)]
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    emit_artifact_module_product_with_key(plan, module, bif_table, key)
}

fn emit_artifact_module_product_with_key(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    if plan.artifact_key.digest() != key.digest() {
        return Err(ArtifactObjectError::ArtifactIdentityMismatch);
    }
    let mut object_module = baseline_object_module(key)?;
    let arena = ArtifactModuleBindingArena::declare(&mut object_module, plan)?;
    let label_map: HashMap<u32, &FunctionIr> = module
        .functions
        .iter()
        .map(|function| (function.entry.0, function))
        .collect();
    let artifact = plan.artifact_key.digest();
    let mut serialized_materials = SerializedArtifactInventory::new();

    for (&definition_identity, definition) in &plan.definitions {
        let canonical_symbol =
            ArtifactFunctionSymbol::new(artifact, definition_identity).linker_name();
        if definition.identity != definition_identity || definition.symbol != canonical_symbol {
            return Err(ArtifactObjectError::NonCanonicalSymbol {
                definition: definition_identity,
            });
        }
        let bound = &arena.definitions[&definition_identity];
        let (mut context, materials) = lower_artifact_definition(
            &mut object_module,
            &arena,
            definition_identity,
            definition,
            module,
            &label_map,
            bif_table,
        )?;
        let materials = materials
            .serialize_artifact_materials()
            .map_err(
                |(ordinal, source)| ArtifactObjectError::MaterialSerialization {
                    definition: definition_identity,
                    ordinal,
                    source,
                },
            )?;
        define_artifact_materials(
            &mut object_module,
            artifact,
            definition_identity,
            &materials,
        )?;
        if !materials.is_empty() {
            serialized_materials.insert(definition_identity, materials);
        }
        arena.validate_completed_clif(definition_identity, &context.func)?;
        define_shared_clif(&mut object_module, bound.func_id, &mut context)?;
    }

    let object = object_module.finish().emit()?;
    let inspected = inspect_artifact_module_object(&object, plan, &serialized_materials)?;
    let manifest = artifact_manifest_from_inspection(key, &object, plan, &inspected)?;
    debug_assert_eq!(manifest.artifact(), artifact);
    Ok(StaticModuleArtifact { object, manifest })
}

/// Emit one exact module's deterministic relocatable object and manifest.
///
/// This is the production seam used by static application assembly. The
/// caller owns construction of the complete [`PersistentArtifactKey`]; the
/// emitter verifies that key against the lowered module's raw BEAM identity,
/// plans the complete admitted definition graph, rejects incompatible imports,
/// and derives both returned halves from final ELF inspection. A valid module
/// with no admitted native definitions returns `Ok(None)` and remains
/// interpreter-only; no empty object or manifest is fabricated.
///
/// The product is not executable by itself. Static linking, descriptor
/// retention, runtime materialization, registration, and generation binding
/// remain separate assembly steps.
///
/// # Errors
///
/// Returns a fail-closed error when planning, consumer projection, lowering,
/// object emission, final inspection, or manifest validation rejects the
/// module.
pub fn emit_static_module_artifact(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_artifact_module_product(&plan, module, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)
        .map_err(StaticArtifactEmissionError::from)
        .map(Some)
}

/// Construct the exact persistent key accepted by the static Cranelift
/// emitter for one runtime identity.
///
/// This keeps backend version and lowering-policy dimensions with the backend
/// that owns them. Assembly supplies only the raw module identity and the
/// exact runtime provenance against which the object is compiled.
///
/// # Errors
///
/// Returns [`PersistentArtifactError`] when `source` is synthetic and has no
/// canonical BEAM byte identity.
pub fn static_artifact_key(
    source: dreamvm_ir::BeamSourceIdentity,
    runtime: RuntimeIdentity,
) -> Result<PersistentArtifactKey, PersistentArtifactError> {
    PersistentArtifactKey::try_new(
        source,
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: NATIVE_ABI_VERSION,
                manifest: ARTIFACT_MANIFEST_ENCODING_VERSION,
                lowering: 1,
                helper: 1,
                dispatch: 1,
                admission: 1,
                deopt: 1,
                continuation: 1,
                cost: 1,
            },
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: cranelift_object::VERSION.to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime,
        },
    )
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactModulePlanner<'a> {
    module: &'a DreamModule,
    artifact: ArtifactKeyDigest,
    bif_table: &'a BifTable,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    rejected_entries: BTreeSet<u32>,
    visiting_entries: BTreeSet<u32>,
    catalog_identities: BTreeMap<u32, NativeFunctionIdentity>,
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlanner<'_> {
    fn plan_entry(&mut self, entry_label: u32) -> Option<NativeFunctionIdentity> {
        if self.rejected_entries.contains(&entry_label) {
            return None;
        }
        if let Some(identity) = self.catalog_identities.get(&entry_label) {
            return Some(*identity);
        }
        if !self.visiting_entries.insert(entry_label) {
            return None;
        }

        let Some(function) = self
            .module
            .functions
            .iter()
            .find(|function| function.entry.0 == entry_label)
            .cloned()
        else {
            self.reject(entry_label);
            return None;
        };

        let (start, end) = function_instruction_range(self.module, &function);
        let instrs = &self.module.instructions[start..end];
        if let Some(plan) = list_filter_rem_ne_zero_plan(&function, instrs, self.bif_table) {
            let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
            self.insert_definition(
                identity,
                true,
                Vec::new(),
                ArtifactEmissionRecipe::ListFilterRemNeZero {
                    entry_label: function.entry.0,
                    cost_pack: plan.cost_pack,
                },
            );
            self.catalog_identities.insert(function.entry.0, identity);
        } else if let Some(mut members) = recursion_scc(self.module, &function, self.bif_table) {
            members.sort_by_key(|member| member.func_ir.entry.0);
            self.plan_scc(&members);
        } else {
            self.plan_ordinary(&function);
        }
        self.visiting_entries.remove(&entry_label);
        self.catalog_identities.get(&entry_label).copied()
    }

    fn plan_ordinary(&mut self, function: &FunctionIr) {
        let (start, end) = function_instruction_range(self.module, function);
        let instrs = &self.module.instructions[start..end];
        if instrs.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            ) && !is_static_append_call_ext(instruction)
                && !is_never_returning_error_call(instruction)
        }) {
            self.reject(function.entry.0);
            return;
        }

        let label_map: HashMap<u32, &FunctionIr> = self
            .module
            .functions
            .iter()
            .map(|candidate| (candidate.entry.0, candidate))
            .collect();
        let fully_inlinable = {
            let mut stack = vec![(function.name.clone(), function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &HashSet::new(),
                false,
                false,
                self.bif_table,
            )
            .is_ok()
        };

        let mut local_labels = Vec::new();
        if !fully_inlinable {
            let native = match plan_native_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            ) {
                Ok(native) => native,
                Err(_) => {
                    self.reject(function.entry.0);
                    return;
                }
            };
            let tails = plan_tail_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                function.entry.0,
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            );
            let targets: HashSet<u32> = native.union(&tails).copied().collect();
            let mut stack = vec![(function.name.clone(), function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            if region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &targets,
                false,
                false,
                self.bif_table,
            )
            .is_err()
            {
                self.reject(function.entry.0);
                return;
            }
            local_labels = ordered_local_targets(instrs, &targets);
        }

        let mut local_contexts = Vec::with_capacity(local_labels.len());
        for callee in local_labels {
            let Some(identity) = self.plan_entry(callee) else {
                self.reject(function.entry.0);
                return;
            };
            local_contexts.push(identity);
        }
        let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
        self.insert_definition(
            identity,
            true,
            local_contexts,
            ArtifactEmissionRecipe::Ordinary {
                entry_label: function.entry.0,
            },
        );
        self.catalog_identities.insert(function.entry.0, identity);
    }

    fn plan_scc(&mut self, members: &[SccMember]) {
        let member_entries: Vec<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        debug_assert!(
            member_entries.windows(2).all(|pair| pair[0] < pair[1]),
            "artifact SCC recipes require canonical member order"
        );
        let member_labels: BTreeSet<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        // This mirrors `plan_recursion_call_outs`: only a nonmember `Call`
        // can be a single-shot call-out. `recursion_admit` rejects every
        // nonmember `CallOnly`, so no tail-call edge class reaches this plan.
        let callout_labels: BTreeSet<u32> = members
            .iter()
            .flat_map(|member| {
                let (start, end) = function_instruction_range(self.module, &member.func_ir);
                self.module.instructions[start..end]
                    .iter()
                    .filter_map(|instruction| match instruction {
                        Instruction::Call { label, .. } if !member_labels.contains(&label.0) => {
                            Some(label.0)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let mut callouts = Vec::with_capacity(callout_labels.len());
        for &callout in &callout_labels {
            let Some(callee) = self
                .module
                .functions
                .iter()
                .find(|function| function.entry.0 == callout)
            else {
                for &member in &member_labels {
                    self.reject(member);
                }
                return;
            };
            if !self.recursion_callout_is_single_shot(callee) {
                for &member in &member_labels {
                    self.reject(member);
                }
                return;
            }
            let Some(identity) = self.plan_entry(callout) else {
                for &member in &member_labels {
                    self.reject(member);
                }
                return;
            };
            callouts.push(identity);
        }

        let tail_return_calls = members.iter().all(|member| member.cache_guarded_x_operands);
        if tail_return_calls && fused_tail_cycle_admitted(self.module, members) {
            for member in members {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                // Fused-tail member jumps select another label inside the
                // same emitted definition context. Only nonmember call-outs
                // consume local-context ordinals.
                self.insert_definition(
                    identity,
                    true,
                    callouts.clone(),
                    ArtifactEmissionRecipe::FusedTail {
                        members: member_entries.clone(),
                        selected_entry: member.func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            }
        } else if !tail_return_calls && fused_non_tail_scc_admitted(self.module, members) {
            if members.len() == 1 {
                let identity = NativeFunctionIdentity::new(
                    members[0].func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                self.insert_definition(
                    identity,
                    true,
                    callouts,
                    ArtifactEmissionRecipe::FusedCall {
                        members: member_entries,
                        selected_entry: members[0].func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            } else {
                let body = canonical_fused_body_identity(members);
                self.insert_definition(
                    body,
                    false,
                    callouts,
                    ArtifactEmissionRecipe::FusedSharedBody {
                        members: member_entries,
                    },
                );
                for member in members {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::FusedEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::FusedEntryWrapper {
                            entry_label: member.func_ir.entry.0,
                            body,
                        },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        } else {
            let body_role = if tail_return_calls {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            let member_bodies: Vec<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, body_role))
                .collect();
            let mut contexts = callouts;
            contexts.extend(member_bodies.iter().copied());
            for body in &member_bodies {
                self.insert_definition(
                    *body,
                    !tail_return_calls,
                    contexts.clone(),
                    ArtifactEmissionRecipe::RecursionBody {
                        members: member_entries.clone(),
                        selected_entry: body.entry_label(),
                        calling_convention: if tail_return_calls {
                            ArtifactCallConvention::Tail
                        } else {
                            ArtifactCallConvention::Standard
                        },
                    },
                );
                if !tail_return_calls {
                    self.catalog_identities.insert(body.entry_label(), *body);
                }
            }
            if tail_return_calls {
                for (member, body) in members.iter().zip(member_bodies) {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::TailEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::TailEntryWrapper { body },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        }

        for &member in &member_labels {
            self.visiting_entries.remove(&member);
        }
    }

    /// Static counterpart of the live JIT's post-compile
    /// `callee_is_single_shot` check. Artifact planning has no executable owner
    /// to inspect, so it applies the same shape constraints before closing a
    /// recursion call-out into the graph.
    fn recursion_callout_is_single_shot(&self, callee: &FunctionIr) -> bool {
        let (start, end) = function_instruction_range(self.module, callee);
        let instrs = &self.module.instructions[start..end];
        if list_filter_rem_ne_zero_plan(callee, instrs, self.bif_table).is_some() {
            return true;
        }
        if instrs.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            )
        }) {
            return false;
        }
        recursion_scc(self.module, callee, self.bif_table).is_none()
            && !has_self_tail_backedge(self.module, callee)
    }

    fn insert_definition(
        &mut self,
        identity: NativeFunctionIdentity,
        catalog_entry: bool,
        local_contexts: Vec<NativeFunctionIdentity>,
        recipe: ArtifactEmissionRecipe,
    ) {
        let definition = ArtifactDefinitionPlan {
            identity,
            symbol: NativeSymbolNamespace::Artifact(self.artifact).function_name(identity),
            catalog_entry,
            local_contexts,
            recipe,
        };
        if let Some(existing) = self.definitions.get(&identity) {
            assert_eq!(
                existing, &definition,
                "one artifact identity must have one canonical definition"
            );
        } else {
            self.definitions.insert(identity, definition);
        }
    }

    fn reject(&mut self, entry_label: u32) {
        self.rejected_entries.insert(entry_label);
        self.visiting_entries.remove(&entry_label);
    }

    fn validate_contexts(&self) {
        let catalog: BTreeSet<_> = self.catalog_identities.values().copied().collect();
        for definition in self.definitions.values() {
            for context in &definition.local_contexts {
                let target = self
                    .definitions
                    .get(context)
                    .expect("every local context identity must name a closed definition");
                if catalog.contains(context) {
                    assert!(
                        target.catalog_entry,
                        "resolved BEAM callee contexts must name catalog entries"
                    );
                }
            }
        }
    }
}

fn ordered_local_targets(instrs: &[Instruction], targets: &HashSet<u32>) -> Vec<u32> {
    let mut ordered = Vec::with_capacity(targets.len());
    for instruction in instrs {
        let label = match instruction {
            Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
            _ => continue,
        };
        if targets.contains(&label) && !ordered.contains(&label) {
            ordered.push(label);
        }
    }
    let mut missing: Vec<u32> = targets
        .iter()
        .copied()
        .filter(|label| !ordered.contains(label))
        .collect();
    missing.sort_unstable();
    ordered.extend(missing);
    ordered
}

fn native_context_bindings(native_plan: &JitNativeCalleePlan) -> Vec<LocalContextBinding> {
    let mut ordered: Vec<&NativeCalleeEdge> = native_plan.edges.values().collect();
    ordered.sort_by_key(|callee| callee.context_ordinal);
    for (ordinal, callee) in ordered.iter().enumerate() {
        assert_eq!(
            callee.context_ordinal, ordinal,
            "native context ordinals must be dense and deterministic"
        );
    }
    let identities: BTreeSet<_> = ordered.iter().map(|callee| callee.identity).collect();
    assert_eq!(
        identities.len(),
        ordered.len(),
        "one native callee identity must occupy one context ordinal"
    );
    assert_eq!(
        ordered.len(),
        native_plan.bindings.len(),
        "every native callee edge must have one JIT binding owner"
    );
    native_plan
        .bindings
        .iter()
        .map(|binding| LocalContextBinding::External(Arc::clone(binding)))
        .collect()
}

fn scc_context_bindings(
    native_plan: &JitNativeCalleePlan,
    member_count: usize,
) -> Vec<LocalContextBinding> {
    let mut bindings = native_context_bindings(native_plan);
    bindings.extend((0..member_count).map(LocalContextBinding::Group));
    bindings
}

/// A compiled callee is SINGLE-SHOT (returns only `JITFRAME_OK` or a
/// no-progress deopt, never a mid-flight unwind/yield) when a recursion body
/// may native-call it and, on a non-OK status, safely re-execute the whole call
/// in the interpreter. Two shapes qualify: the list-filter-rem shim (one native
/// call, OK-or-deopt), and a plain non-recursive leaf with no self-tail backedge
/// (the S3b loop is the only leaf that can return `JITFRAME_YIELD`). The shim's
/// IR carries a self-tail `call_only`, so it must be recognised BEFORE the
/// backedge check, which its IR would otherwise fail.
fn callee_is_single_shot(
    module: &DreamModule,
    callee_ir: &FunctionIr,
    compiled: &CompiledFunction,
    bif_table: &BifTable,
) -> bool {
    let (s, e) = function_instruction_range(module, callee_ir);
    let slice = &module.instructions[s..e];
    if list_filter_rem_ne_zero_plan(callee_ir, slice, bif_table).is_some() {
        return true;
    }
    !compiled.recursive && !has_self_tail_backedge(module, callee_ir)
}

// ---------------------------------------------------------------------------
// Instruction range for a function
// ---------------------------------------------------------------------------

fn function_instruction_range(module: &DreamModule, func_ir: &FunctionIr) -> (usize, usize) {
    let entry_ip = *module.label_offsets.get(&func_ir.entry).unwrap_or(&0);

    // `func_ir.entry` is the label immediately *after* this function's own
    // `FuncInfo` (DREAM IR contract -- see `dreamvm-ir::lower`). The scan
    // therefore starts past the current function's prologue, so the FIRST
    // `FuncInfo` it encounters is the NEXT function's prologue: that is where
    // this function's slice ends. Waiting for a second `FuncInfo` would swallow
    // the entire next function and let its opcodes leak into this function's
    // unsupported-opcode pre-scan (misclassifying a JIT-safe leaf as
    // interpreter-only based on a sibling's instructions).
    let end_ip = {
        let mut end = module.instructions.len();
        for ip in entry_ip..module.instructions.len() {
            if let Instruction::FuncInfo { .. } = &module.instructions[ip] {
                end = ip;
                // Back up past the next function's preceding info-label, if any,
                // so it is not pulled into this function's slice.
                if ip > 0 && matches!(&module.instructions[ip - 1], Instruction::Label { .. }) {
                    end = ip - 1;
                }
                break;
            }
        }
        end
    };

    (entry_ip, end_ip)
}

// ---------------------------------------------------------------------------
// The 5-arg shim signature
// ---------------------------------------------------------------------------

fn helper_sig(m: &impl Module) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    for _ in 0..5 {
        sig.params.push(AbiParam::new(I64));
    }
    sig.returns.push(AbiParam::new(I64));
    sig
}

fn main_sig(m: &impl Module, call_conv: Option<CallConv>) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    if let Some(call_conv) = call_conv {
        sig.call_conv = call_conv;
    }
    sig.params.push(AbiParam::new(I64)); // frame_ptr
    sig.params.push(AbiParam::new(I64)); // ctx_ptr
    sig.returns.push(AbiParam::new(I64)); // status
    sig
}

// ---------------------------------------------------------------------------
// Compiler state
// ---------------------------------------------------------------------------

struct State {
    materials: MaterializationStore,
    /// Label-target Cranelift blocks, keyed by `(inline_instance_id, label_n)`.
    ///
    /// Raw label numbers are unique per module, but S3a inter-function inlining
    /// (see `docs/perf/experiments/jit-s3-inter-function-inlining.md`) can splice
    /// the SAME callee twice into one region, so its labels appear twice and must
    /// map to DISTINCT blocks. Namespacing by a per-splice instance id keeps the
    /// head (id 0) and each inlined body on disjoint blocks. A plain leaf compile
    /// only ever uses instance id 0.
    label_blocks: HashMap<(u32, u32), Block>,
    native_recursion_sites: Vec<NativeRecursionSite>,
    /// When true, continuation stack base/cap SSA Variables are active
    /// (multi-member SCC only -- avoids register pressure on single-function
    /// recursion like fib where the tighter body makes extra live registers
    /// costly).
    use_cont_vars: bool,
    cont_stack_var: Variable,
}

impl State {
    fn new() -> Self {
        Self {
            materials: MaterializationStore::default(),
            label_blocks: HashMap::new(),
            native_recursion_sites: Vec::new(),
            use_cont_vars: false,
            cont_stack_var: Variable::from_u32(0),
        }
    }

    fn pin_literal(&mut self, t: Term) -> MaterialRef {
        self.materials.pin_literal(t)
    }

    fn pin_cases(&mut self, cases: Vec<(Term, u32)>) -> MaterialRef {
        self.materials.pin_cases(cases)
    }

    /// Retain a typed `put_tuple` element-encoding slice and return its material
    /// ordinal. Literal elements remain typed references until the exact code
    /// binding projects the complete runtime encoding.
    fn pin_encodings(&mut self, encs: Vec<MaterialOperand>) -> MaterialRef {
        self.materials.pin_encodings(encs)
    }

    /// Retain a `bs_match` command list and return its material ordinal and
    /// length. The exact code binding owns the cloned list so `shim_bs_match`
    /// can read its runtime projection after the source module is purged.
    fn pin_bs_commands(&mut self, commands: Vec<BsMatchCommand>) -> (MaterialRef, u64) {
        let (material, len) = self.materials.pin_bs_commands(commands);
        (material, len as u64)
    }
}

/// LIT_FLAG: high bit set means the u64 is a pointer to a `Term`.
const LIT_FLAG: u64 = MATERIAL_LITERAL_FLAG;
const Y_REG_FLAG: u64 = 1 << 62;

fn load_material_address(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    material: MaterialRef,
) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_MATERIALS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(material.ordinal() * std::mem::size_of::<usize>())
            .expect("material table offset fits Cranelift's i32 displacement"),
    )
}

fn load_local_context(builder: &mut FunctionBuilder<'_>, ctx_ptr: Value, ordinal: usize) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_LOCAL_CONTEXTS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(ordinal * std::mem::size_of::<usize>())
            .expect("local context table offset fits Cranelift's i32 displacement"),
    )
}

/// Per-field Y-destination flag for the `get_list` packed `(hd << 32) | tl`
/// encoding. The top bit of each 32-bit field marks a Y-register destination;
/// the low 31 bits are the index. Kept in sync with the shim-side constant of
/// the same name. Only recursion mode emits Y destinations (the saved-head cons
/// pattern); the leaf path emits X destinations, leaving the flag clear.
const GETLIST_DST_Y_FLAG: u32 = 1 << 31;

/// Encode one `get_list` destination register into a 32-bit packed field.
fn encode_get_list_dst(dst: Register) -> u32 {
    match dst {
        Register::X(i) => u32::from(i),
        Register::Y(i) => u32::from(i) | GETLIST_DST_Y_FLAG,
    }
}

/// S3a inline budget: the maximum total IR-instruction count that may be spliced
/// into one region (the head plus the transitive closure of its inlined callees).
/// Bounds code size and Cranelift compile time; a region that would exceed it is
/// rejected whole and the head stays interpreter-only. See
/// `docs/perf/experiments/jit-s3-inter-function-inlining.md` (Q1).
const S3_INLINE_BUDGET: usize = 256;

/// Compile-time choices that can change the native definition graph.
///
/// The live JIT keeps its benchmark-only environment controls. Persistent
/// artifacts use [`Self::ARTIFACT`], whose values are fixed inputs to the
/// versioned lowering/admission policy rather than ambient process state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeLoweringPolicy {
    inline_budget: usize,
    force_inline_only: bool,
}

impl NativeLoweringPolicy {
    const ARTIFACT: Self = Self {
        inline_budget: S3_INLINE_BUDGET,
        force_inline_only: false,
    };

    fn jit() -> Self {
        Self {
            inline_budget: s3_inline_budget(),
            force_inline_only: force_inline_only(),
        }
    }
}

/// The effective inline budget, overridable via `DREAM_JIT_BUDGET` for the S3d
/// budget-bump A/B (comparing "raise the budget so S3a inlines the repeated head"
/// against the native JIT->JIT call). Read once. NOT a production knob -- it
/// exists so the perf lab can measure the inline-N-copies stopgap at realistic
/// head sizes without a recompile; unset it falls back to `S3_INLINE_BUDGET`.
fn s3_inline_budget() -> usize {
    use std::sync::OnceLock;
    static BUDGET: OnceLock<usize> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        std::env::var("DREAM_JIT_BUDGET")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(S3_INLINE_BUDGET)
    })
}

/// When `DREAM_JIT_FORCE_INLINE` is set, `plan_native_targets` returns no native
/// targets, forcing every eligible callee onto the S3a inline path. Read once.
/// Bench-only (the budget-bump baseline leg of the S3d A/B), not a production
/// knob -- it lets the lab measure inline-N-copies vs native-call on the same
/// module by toggling an env var instead of recompiling.
fn force_inline_only() -> bool {
    use std::sync::OnceLock;
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| std::env::var_os("DREAM_JIT_FORCE_INLINE").is_some())
}

// ---------------------------------------------------------------------------
// Scratch X-register slot allocation
//
// The high end of the X-register array (X_REG_COUNT = 1024) is reserved for
// internal JIT temporaries. Normal BEAM code never generates X-register
// references above ~255; these slots are invisible to user bytecode.
//
// Allocated slots:
//   1008..=1017 -- BIF Y-dst per-call-site scratch (BIF_Y_SCRATCH_BASE, 10 slots)
//   1019        -- Swap X<->X temp
//   1021        -- materialize_two second literal
//   1022        -- materialize_two/one first literal; emit_move Y->Y second step
//   1023        -- emit_move Y->Y scratch
//
// Slot 1020 was previously shared by all Bif2/GcBif2/Bif1/GcBif1 Y-dst
// operations. Using a per-call-site counter (A.10 fix) eliminates any
// possibility of two consecutive BIF-with-Y-dst instructions aliasing the
// same scratch slot -- e.g. if a future pass reads X[scratch] between the
// shim call and the copy-to-Y, or if the fail-label path observes a stale
// value from a prior BIF.
const BIF_Y_SCRATCH_BASE: usize = 1008;
const BIF_Y_SCRATCH_SLOTS: usize = 10; // 1008..=1017
const JIT_SMALL_INT_SELECT_MAX_CASES: usize = DreamModule::SELECT_VAL_INDEX_MIN_CASES - 1;

/// Encode an operand for the comparison shims.
///
/// X-register: just the index as u64.
/// Literal: a typed material reference; codegen loads its runtime address from
/// the exact `CodeCtx` and applies `LIT_FLAG` at execution time.
/// Y-register: not supported at Tier 1 -- the pre-scan (`unsupported_name`)
/// must reject any instruction with a Y-register comparison operand before
/// this function is called. Callers must ensure Y-register operands are caught
/// in the pre-scan; this is checked by the `has_y_operand` predicate.
fn encode_cmp_operand(state: &mut State, op: &Operand) -> MaterialOperand {
    match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(_)) => {
            // Pre-scan invariant violated: Y-register in comparison operand.
            // This branch is dead in correct compilations. Return a sentinel
            // that encodes a nil literal so codegen is well-formed even if
            // somehow reached; the function should have been rejected earlier.
            MaterialOperand::literal(state.pin_literal(Term::nil()))
        }
        Operand::Literal(t) => MaterialOperand::literal(state.pin_literal(t.as_term().clone())),
    }
}

fn encode_process_operand(state: &mut State, op: &Operand) -> MaterialOperand {
    match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(i)) => MaterialOperand::immediate(Y_REG_FLAG | u64::from(*i)),
        Operand::Literal(t) => MaterialOperand::literal(state.pin_literal(t.as_term().clone())),
    }
}

fn emit_material_operand(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    operand: MaterialOperand,
) -> Value {
    match operand {
        MaterialOperand::Immediate(value) => builder.ins().iconst(I64, value as i64),
        MaterialOperand::Literal(material) => {
            let address = load_material_address(builder, ctx_ptr, material);
            builder.ins().bor_imm(address, LIT_FLAG as i64)
        }
    }
}

/// Encode a destination register into the operand encoding the shims decode:
/// an X-register is its raw index, a Y-register carries [`Y_REG_FLAG`]. Used for
/// the `bs_start_match` context destination (X or Y).
fn encode_register(reg: Register) -> u64 {
    match reg {
        Register::X(i) => u64::from(i),
        Register::Y(i) => Y_REG_FLAG | u64::from(i),
    }
}

/// The destination register a `bs_match` command extracts into, if any. The
/// `ensure_*`/`=:=`/`skip` commands bind nothing; the extract commands
/// (integer/binary/get_tail/utf8/16/32) each write one register.
fn bs_command_dst(cmd: &BsMatchCommand) -> Option<Register> {
    match cmd {
        BsMatchCommand::Integer { dst, .. }
        | BsMatchCommand::Binary { dst, .. }
        | BsMatchCommand::GetTail { dst, .. }
        | BsMatchCommand::Utf8 { dst, .. }
        | BsMatchCommand::Utf16 { dst, .. }
        | BsMatchCommand::Utf32 { dst, .. } => Some(*dst),
        BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Main compiler entry
// ---------------------------------------------------------------------------

/// S3b self-tail loop parameters threaded through `emit_instrs`: a `CallOnly` in
/// the HEAD instance (`inst_id == 0`) whose target `label` + `arity` match the head
/// is lowered as a native backedge with a per-iteration reduction check, instead of
/// being rejected. Increment 1 covers self-tail recursion only.
#[derive(Clone, Copy)]
struct SelfLoop {
    /// The head's entry label -- the backedge target (block key `(0, label)`).
    label: u32,
    /// The head's arity; the `CallOnly` must match it to be a valid self-tail.
    arity: u32,
    /// The block that stores the spent budget and returns `JITFRAME_YIELD`.
    yield_block: Block,
}

/// Recursion-mode parameters (Shape-1 non-tail recursion) threaded through
/// `emit_instrs`. Present (`Some`) only when the head participates in a local
/// recursion SCC (increment 1's depth-1 self-`Call` is the `|S|=1` special
/// case); then the region is compiled with UNWIND-to-interpreter semantics
/// instead of the leaf deopt-re-run: every potential deopt spills the live
/// activation frame and returns [`JITFRAME_UNWIND`], and each native
/// member-call charges reductions + propagates a callee unwind. See
/// `docs/perf/experiments/jit-recursion-deopt.md`.
#[derive(Clone)]
struct RecursionCtx {
    /// Every SCC member's entry label -> (its `FuncId`, its arity). A `Call`
    /// whose target is a member lowers to a native call to that member's
    /// `FuncId` (self-recursion is the singleton-map case). Batch-compiled: all
    /// members' `FuncId`s are declared before any body is defined, so a
    /// cross-member call resolves. `Arc` so each member's context shares the one
    /// map (cheap clone; the map is built once per SCC).
    members: Arc<HashMap<u32, (FuncId, u32, usize)>>,
    /// Module-level ip of the FIRST instruction in THIS member's slice, so a
    /// slice-relative index `i` maps to the module-level resume ip `base_ip + i`.
    /// Per-member (each member's slice starts at a different module ip).
    base_ip: usize,
    /// True for a multi-function tail-call cycle. These members repeatedly enter
    /// with the same fixnum accumulator shape, so guarded X operands are worth
    /// caching in the segment lattice until the next member edge flush.
    cache_guarded_x_operands: bool,
    /// True when this recursion body is an internal `tail` calling-convention
    /// function. Member `CallOnly` edges can then lower to Cranelift
    /// `return_call`, while a normal-ABI wrapper remains the public JIT entry.
    tail_return_calls: bool,
    /// Member entry labels for a fused multi-function tail cycle. When present,
    /// a member `CallOnly` to one of these labels lowers to a checked in-function
    /// jump instead of a native member call.
    fused_tail_labels: Arc<HashSet<u32>>,
    /// Member entry labels for a fused NON-tail recursion SCC. When present, a
    /// member `Call` pushes a continuation ID into `JitFrame.cont_stack` and
    /// jumps to the callee label inside this native body. `Return` pops and
    /// dispatches to the saved continuation block.
    fused_call_labels: Arc<HashSet<u32>>,
    /// Public entry labels carried by a shared fused NON-tail SCC body. Public
    /// wrappers store one label in `JitFrame.entry_label`; the shared body
    /// dispatches to that member before running the concatenated SCC graph.
    fused_entry_labels: Arc<Vec<u32>>,
    /// True for the admitted arity-1 fixnum non-tail SCC shape where the hot
    /// recursive state is carried as raw i64 block parameters and continuation
    /// payloads. Shape misses bail back to the interpreter; budget unwinds
    /// materialize the current raw state before spilling.
    typed_hot_state: bool,
}

#[derive(Clone, Copy)]
struct ContinuationSite {
    id: i64,
    block: Block,
    resume_ip: i64,
    y_len: i64,
}

#[derive(Clone, Copy)]
enum UnwindMaterialization {
    Boxed,
    RawTailArgs { arity: usize, carries_fcalls: bool },
    TypedCurrent,
}

#[derive(Clone, Copy)]
struct PendingUnwindBlock {
    block: Block,
    resume_ip: i64,
    y_len: i64,
    /// Cost charged before an instruction took this no-progress miss edge.
    /// The interpreter resumes at that instruction and owns its charge.
    replay_cost: i32,
    materialization: UnwindMaterialization,
}

#[derive(Clone, Copy)]
struct PendingNativeYieldBlock {
    block: Block,
    fallback_block: Block,
    target_label: i64,
    cont_id: i64,
    resume_ip: i64,
    y_len: i64,
}

#[derive(Clone, Copy)]
struct PendingProcessExitBlock {
    block: Block,
    resume_ip: i64,
    y_len: i64,
    step: ProcessExitStep,
}

/// One inlined caller that must be rebuilt if a nested heap reservation exits
/// the native region. Ordered outermost to innermost while emitting code; the
/// unwind path spills it in reverse order after the current activation.
#[derive(Clone, Copy)]
struct InlineUnwindFrame {
    resume_ip: usize,
    y_len: usize,
}

#[derive(Clone, Copy)]
enum ProcessExitStep {
    Continue,
    Wait,
}

/// Cross-module `CallExt`/`CallExtOnly` native-lowering context (P1/P2).
///
/// Threaded through `emit_body` -> `emit_instrs` so the `CallExt`/`CallExtOnly`
/// arms can lower a cross-module call to a `call_indirect` through the target's
/// persistent dispatch slot, guarded by the code-load epoch. `epoch0` is the
/// code-load epoch snapshotted at compile time. Empty (`Default`) for every
/// non-cross-module region: a leaf / S3a-inline / S3d-native / recursion body
/// contains no `CallExt`, so the arms never fire.
#[derive(Default)]
struct ExtCallCtx {
    raw_fixnum: HashMap<DispatchKey, ExtRawFixnumOp>,
    /// Gate-2 dispatch-slot resolution: a plain ext target's persistent
    /// dispatch slot. The `Arc` keeps each slot nameable during emission; the
    /// slot's LIFETIME guarantee comes from the `DispatchTable`, which never
    /// removes slots (see `crate::dispatch`).
    slots: HashMap<DispatchKey, Arc<DispatchSlot>>,
    /// Slot keys in deterministic first-IR-encounter order. Generated code uses
    /// the index in this vector, never `HashMap` iteration order.
    slot_order: Vec<DispatchKey>,
    epoch0: u64,
    epoch_owner: Arc<dreamvm_interp::CodeLoadEpoch>,
}

impl ExtCallCtx {
    fn slot_ordinal(&self, key: &DispatchKey) -> Option<usize> {
        self.slot_order
            .iter()
            .position(|candidate| candidate == key)
    }

    fn code_binding_spec(
        &self,
        materials: MaterializationStore,
        local_contexts: Vec<LocalContextBinding>,
    ) -> CodeBindingSpec {
        let owners = self
            .slot_order
            .iter()
            .map(|key| Arc::clone(self.slots.get(key).expect("planned ext slot")))
            .collect();
        CodeBindingSpec {
            epoch_owner: Some(Arc::clone(&self.epoch_owner)),
            slot_owners: owners,
            materials,
            local_contexts,
        }
    }
}

/// Byte offset of `JitFrame.fcalls`, for the S3b backedge reduction check to
/// load/store it directly from generated code (no per-iteration shim call).
/// `#[repr(C)]` makes the layout stable; `offset_of!` keeps this honest if a field
/// is ever reordered.
const FCALLS_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, fcalls) as i32;
const CONT_STACK_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, cont_stack) as i32;
const CONT_LEN_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, cont_len) as i32;
const CONT_CAP_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, cont_cap) as i32;
const ENTRY_LABEL_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, entry_label) as i32;
const NATIVE_YIELD_ALLOWED_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_yield_allowed) as i32;
const NATIVE_RESUME_LABEL_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_label) as i32;
const NATIVE_RESUME_CONT_ID_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_cont_id) as i32;
const NATIVE_RESUME_X0_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_x0) as i32;
const NATIVE_RESUME_Y0_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_y0) as i32;
const NATIVE_RESUME_Y_LEN_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_y_len) as i32;
const NATIVE_RESUME_IP_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, native_resume_ip) as i32;

/// Emit `frame.fcalls -= cost` into the CURRENT Cranelift block -- the #207
/// CFG-aware per-block reduction charge. Called once per emitted instruction
/// (into the block that executes it) so the total charged over any executed path
/// equals the interpreter's per-dispatch `StandardCost` charge on that same path.
/// A `cost == 0` op (guard / comparison / `Deallocate` / `LoopRec`) emits NO
/// arithmetic, so a guard-heavy block stays free of reduction bookkeeping. The
/// load/store is an `i32` at `FCALLS_OFFSET` (the same access the S3b backedge and
/// the former entry-charge used); `MemFlagsData::trusted()` because the frame pointer
/// is always valid for the native call's duration.
fn charge_reductions(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cost: i32,
) {
    if cost == 0 {
        return;
    }
    let fc = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
    let fc2 = builder.ins().iadd_imm(fc, i64::from(-cost));
    builder
        .ins()
        .store(MemFlagsData::trusted(), fc2, frame_ptr, FCALLS_OFFSET);
}

struct HotBudget {
    fcalls: Option<Value>,
    pending: i32,
}

impl HotBudget {
    fn new(fcalls: Option<Value>) -> Self {
        Self { fcalls, pending: 0 }
    }

    fn charge(&mut self, cost: i32) {
        if cost != 0 {
            self.pending += cost;
        }
    }

    fn value(&mut self, builder: &mut FunctionBuilder<'_>) -> Value {
        self.flush(builder);
        self.fcalls.expect("hot-state edge must carry raw fcalls")
    }

    fn set(&mut self, fcalls: Option<Value>) {
        self.fcalls = fcalls;
        self.pending = 0;
    }

    fn flush(&mut self, builder: &mut FunctionBuilder<'_>) {
        if self.pending == 0 {
            return;
        }
        let fc = self.fcalls.expect("hot-state block must carry raw fcalls");
        self.fcalls = Some(builder.ins().iadd_imm(fc, i64::from(-self.pending)));
        self.pending = 0;
    }
}

fn typed_hot_cont_len_value(
    cont_len: Option<cranelift_codegen::ir::Value>,
) -> cranelift_codegen::ir::Value {
    cont_len.expect("typed hot-state edge must carry raw continuation length")
}

fn emit_store_fcalls(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
) {
    builder
        .ins()
        .store(MemFlagsData::trusted(), fcalls, frame_ptr, FCALLS_OFFSET);
}

fn emit_store_typed_cont_len(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    builder.ins().store(
        MemFlagsData::trusted(),
        cont_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

fn pack_resume_and_len(resume_ip: i64, len: i64) -> i64 {
    debug_assert!(resume_ip >= 0);
    debug_assert!(len >= 0);
    (((resume_ip as u64) << 32) | (len as u64 & 0xffff_ffff)) as i64
}

fn process_source_ip(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(idx)
}

fn source_ip_after(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| process_source_ip(source_ips, idx) + 1)
}

fn process_y_len(y_depth: &[usize], idx: usize) -> usize {
    y_depth.get(idx).copied().unwrap_or(0)
}

fn push_process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    resume_ip: usize,
    y_len: usize,
    step: ProcessExitStep,
) -> Block {
    let block = builder.create_block();
    pending.push(PendingProcessExitBlock {
        block,
        resume_ip: resume_ip as i64,
        y_len: y_len as i64,
        step,
    });
    block
}

fn process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    idx: usize,
) -> Block {
    push_process_exit_block(
        builder,
        pending,
        process_source_ip(source_ips, idx),
        process_y_len(y_depth, idx),
        ProcessExitStep::Continue,
    )
}

fn process_label_resume(
    instrs: &[Instruction],
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    label: Label,
) -> Option<(usize, usize)> {
    instrs
        .iter()
        .position(|instr| matches!(instr, Instruction::Label { n } if *n == label.0))
        .map(|idx| {
            (
                process_source_ip(source_ips, idx),
                process_y_len(y_depth, idx),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn emit_native_recursion_yield_return(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    target_label: i64,
    cont_id: i64,
    resume_ip: i64,
    y_len: i64,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let label = builder.ins().iconst(I64, target_label);
    builder.ins().store(
        MemFlagsData::trusted(),
        label,
        frame_ptr,
        NATIVE_RESUME_LABEL_OFFSET,
    );
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(
        MemFlagsData::trusted(),
        id,
        frame_ptr,
        NATIVE_RESUME_CONT_ID_OFFSET,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        x0,
        frame_ptr,
        NATIVE_RESUME_X0_OFFSET,
    );
    let y0 = y0.unwrap_or_else(|| builder.ins().iconst(I64, 0));
    builder.ins().store(
        MemFlagsData::trusted(),
        y0,
        frame_ptr,
        NATIVE_RESUME_Y0_OFFSET,
    );
    let y_len = builder.ins().iconst(I64, y_len);
    builder.ins().store(
        MemFlagsData::trusted(),
        y_len,
        frame_ptr,
        NATIVE_RESUME_Y_LEN_OFFSET,
    );
    let rip = builder.ins().iconst(I64, resume_ip);
    builder.ins().store(
        MemFlagsData::trusted(),
        rip,
        frame_ptr,
        NATIVE_RESUME_IP_OFFSET,
    );
    let status = builder
        .ins()
        .iconst(I64, JITFRAME_NATIVE_RECURSION_YIELD as i64);
    builder.ins().return_(&[status]);
}

fn emit_cont_push(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_id: i64,
    overflow_block: Block,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let push_block = builder.create_block();
    builder
        .ins()
        .brif(has_space, push_block, &[], overflow_block, &[]);
    builder.seal_block(push_block);
    builder.switch_to_block(push_block);

    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, slot, 0);
    let next_len = builder.ins().iadd_imm(len, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

fn emit_typed_cont_push(
    builder: &mut FunctionBuilder<'_>,
    stack_base: cranelift_codegen::ir::Value,
    cont_id: i64,
    payload: cranelift_codegen::ir::Value,
    len: cranelift_codegen::ir::Value,
    overflow_block: Block,
    // When `len` is a length that was just POPPED off the continuation stack (a
    // sibling-call re-descend, e.g. fib's second call writing over the slot the
    // first call's continuation was read from), the slot at `[stack_base +
    // len*8]` was already proven in-bounds by the pop that read it -- writing it
    // back cannot overflow. Skip the per-push capacity check in that case (L1a
    // in-place store / L1b re-descend hoist). The check stays for a GROWTH push
    // (`len` from the entry / loop-head), which advances into a fresh slot and
    // must still bail on a too-deep native recursion.
    skip_capacity_check: bool,
) -> cranelift_codegen::ir::Value {
    let next_len = builder.ins().iadd_imm(len, 2);
    if !skip_capacity_check {
        // Bake capacity as a compile-time constant (JIT_CONT_STACK_SLOTS) to
        // avoid threading it as a live SSA value. This frees one callee-saved
        // register, shortening the function prologue for cross-member native calls.
        let has_space = builder.ins().icmp_imm(
            IntCC::UnsignedLessThanOrEqual,
            next_len,
            JIT_CONT_STACK_SLOTS as i64,
        );
        let push_block = builder.create_block();
        builder
            .ins()
            .brif(has_space, push_block, &[], overflow_block, &[]);
        builder.seal_block(push_block);
        builder.switch_to_block(push_block);
    }

    let offset = builder.ins().ishl_imm(len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, id_slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), payload, payload_slot, 0);
    next_len
}

fn emit_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    emit_cont_id_dispatch(builder, id, continuations, JITFRAME_BAIL as i64);
}

#[allow(clippy::too_many_arguments)]
fn emit_typed_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    stack_base: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    return_value: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    let empty = builder.ins().icmp_imm(IntCC::Equal, cont_len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        return_value,
        0,
    );
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(cont_len, -2);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);
    emit_typed_cont_id_dispatch(
        builder,
        id,
        return_value,
        payload,
        fcalls,
        new_len,
        continuations,
    );
}

fn emit_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    default_status: i64,
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, site.block, &[], next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, default_status);
    builder.ins().return_(&[status]);
}

fn emit_typed_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    return_value: cranelift_codegen::ir::Value,
    payload: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(
            is_site,
            site.block,
            &[
                BlockArg::from(return_value),
                BlockArg::from(payload),
                BlockArg::from(fcalls),
                BlockArg::from(cont_len),
            ],
            next,
            &[],
        );
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

fn emit_fused_entry_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    entry_labels: &[u32],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
    raw_arity: Option<usize>,
    typed_fcalls: Option<cranelift_codegen::ir::Value>,
    typed_cont_len: Option<cranelift_codegen::ir::Value>,
    miss_block: Option<Block>,
) {
    let selected = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, ENTRY_LABEL_OFFSET);
    // Pre-guard X-register operands ONCE before the entry-label dispatch.
    // For an N-member SCC of arity A, this avoids (N-1)*A redundant X-register
    // loads, tag checks, and deopt branches. The guarded values are stored in
    // SSA Variables so Cranelift threads them across the dispatch blocks.
    let guard_vars: Vec<Variable> = if let Some(arity) = raw_arity {
        let miss = miss_block.expect("typed fused entry dispatch needs a miss block");
        (0..arity)
            .map(|i| {
                let val = emit_guarded_x_fixnum_value(builder, frame_ptr, miss, i);
                let var = builder.declare_var(I64);
                builder.def_var(var, val);
                var
            })
            .collect()
    } else {
        Vec::new()
    };
    for &label in entry_labels {
        let target = *label_blocks
            .get(&(inst_id, label))
            .expect("fused entry label must exist in the shared body");
        let next = builder.create_block();
        let is_entry = builder
            .ins()
            .icmp_imm(IntCC::Equal, selected, i64::from(label));
        let mut args: Vec<BlockArg> = guard_vars
            .iter()
            .map(|&var| BlockArg::from(builder.use_var(var)))
            .collect();
        if let Some(fcalls) = typed_fcalls {
            args.push(BlockArg::from(fcalls));
        }
        if let Some(cont_len) = typed_cont_len {
            args.push(BlockArg::from(cont_len));
        }
        builder.ins().brif(is_entry, target, &args, next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

fn emit_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

fn emit_typed_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -2);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let id_slot = builder.ins().iadd(stack, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        emit_materialize_typed_y_frame(
            builder, helper_abi, frame_ptr, ctx_ptr, zero, payload, site.y_len,
        );
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

#[allow(clippy::too_many_arguments)]
fn emit_materialize_typed_current_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    y_len: i64,
) {
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, x0, 0);
    if let Some(y0) = y0 {
        emit_materialize_typed_y_frame(builder, helper_abi, frame_ptr, ctx_ptr, zero, y0, y_len);
    } else {
        let lenv = builder.ins().iconst(I64, y_len);
        builder
            .ins()
            .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_materialize_typed_y_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    y0: cranelift_codegen::ir::Value,
    y_len: i64,
) {
    let lenv = builder.ins().iconst(I64, y_len);
    builder
        .ins()
        .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    if y_len == 0 {
        return;
    }
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        y0,
        BIF_Y_SCRATCH_BASE,
    );
    emit_move_x_y_shim(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        BIF_Y_SCRATCH_BASE,
        0,
    );
    let cleanup = builder.ins().iconst(I64, 0);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        cleanup,
        BIF_Y_SCRATCH_BASE,
    );
}

/// Byte offset of `JitFrame.x_regs` (the `*mut Term` X-register slab base), for
/// the Tier-2 fixnum fast path to load an operand's tagged word inline (no shim).
/// `#[repr(C)]` on the frame + `#[repr(transparent)]` on `Term` make the resulting
/// `load.i64` at an 8-byte stride a sound read of the tagged word.
const X_REGS_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, x_regs) as i32;

/// Byte offsets of `JitFrame.y_regs` / `JitFrame.y_len`, for the Tier-2 fixnum
/// fast path's inline Y-operand load (`Y(i)` = `y_regs[y_len-1-i]`, the same
/// top-relative convention the shims and the interpreter share).
const Y_REGS_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, y_regs) as i32;
const Y_LEN_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, y_len) as i32;
const Y_CAP_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, y_cap) as i32;
const STACK_WORDS_OFFSET: i32 = std::mem::offset_of!(crate::frame::JitFrame, stack_words) as i32;
const FAST_STACK_LIMIT_OFFSET: i32 =
    std::mem::offset_of!(crate::frame::JitFrame, fast_stack_limit) as i32;

/// Lower one function body under a pre-declared `func_id`, but do not submit
/// it to the backend yet. The object adapter validates the completed CLIF at
/// this boundary before definition; the JIT wrapper below defines it directly.
#[allow(clippy::too_many_lines)]
fn lower_body(
    jit_module: &mut impl Module,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    func_id: FuncId,
    bif_table: &BifTable,
    call_conv: Option<CallConv>,
    source_ips: Option<&[usize]>,
    process_mode: bool,
) -> Result<(State, Context), JitError> {
    // Per-module reverse map: a callee's entry label -> its `FunctionIr`. S3a
    // resolves a local `Call { label }` to the callee IR through this so the
    // callee's instruction slice can be spliced into the head's native region.
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();

    // Rebuild the (deterministic) main signature for this Context. The function
    // is already declared by the caller under `func_id` with this same signature.
    let main_sig = main_sig(jit_module, call_conv);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, func_id.as_u32()), main_sig);

    let mut state = State::new();
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let helper_abi = HelperCallAbi {
        signature: builder.import_signature(helper_sig(jit_module)),
    };

    // Pre-allocate the entry block. Label-target blocks are created per inline
    // instance inside `emit_instrs` (the head is instance 0), so a spliced
    // callee's labels land on their own namespaced blocks.
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    let deopt_block = builder.create_block();
    // S3b: the self-tail loop backedge branches here when its reduction budget is
    // spent, to return JITFRAME_YIELD. Loop state is already live in the X bank.
    // (Unreachable + DCE'd for a function with no self-tail backedge.)
    let yield_block = builder.create_block();

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];

    // Convenience: constants.
    let zero = builder.ins().iconst(I64, 0);

    // For multi-member recursion SCCs (e.g. mutual recursion), load the
    // continuation stack base and capacity once at function entry and thread
    // them as SSA Variables. These frame fields are invariant for the
    // function's lifetime. Single-function recursion (e.g. fib) skips this:
    // the tighter body makes the extra live registers costly (measured +5%
    // cycles on fib from register pressure).
    state.use_cont_vars = rec.as_ref().is_some_and(|r| r.members.len() >= 2);
    if state.use_cont_vars {
        state.cont_stack_var = builder.declare_var(I64);
        let sv = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
        builder.def_var(state.cont_stack_var, sv);
    }

    // S3b self-tail loop descriptor: a `CallOnly` in the head (inst_id 0) whose
    // target label + arity match THIS function is a native backedge. Reductions are
    // charged PER BLOCK through the loop body (CFG-exact, `charge` below), so a
    // branchy loop body bills only its TAKEN arm each iteration, matching the
    // interpreter's per-iteration charge exactly. The backedge merely CHECKS the
    // already-decremented budget and yields or loops.
    let self_loop = SelfLoop {
        label: func_ir.entry.0,
        arity: func_ir.arity,
        yield_block,
    };

    // #207 EXACT (CFG-aware, K3): the interpreter charges `StandardCost::cost`
    // against `fcalls` for every instruction it DISPATCHES (main dispatch loop),
    // then yields when the budget is spent. A JIT'd leaf / S3a-inline / S3d-native
    // / S3e-tail region runs natively and must consume the SAME reductions on the
    // SAME executed path, or a process routing through the JIT diverges from the
    // interpreter (scheduler fairness + `process_info(reductions)`).
    //
    // The charge is emitted PER BASIC BLOCK inside `emit_instrs`: each instruction
    // decrements `frame.fcalls` by its `StandardCost` into the block that executes
    // it (`charge_reductions`). A conditional branch therefore pays ONLY the taken
    // arm -- the un-taken arm's charge lives in a block that never runs -- and an
    // S3a-inlined callee pays its spliced body, because the inline recursion emits
    // AND charges the callee's instructions. This is EXACT against the
    // interpreter, unlike the earlier static entry-sum, which over-charged a
    // branchy region by its un-taken arm and under-charged an inlined subtree by
    // the un-summed callee body. A native (S3d/S3e) or cross-module callee charges
    // its OWN body over the shared frame; the caller charges only the call
    // instruction itself (matching the interpreter's one-reduction call dispatch).
    // `execute_jit` threads `frame.fcalls` back on the OK/YIELD path; a deopt
    // discards it and the interp re-run charges its own budget, so no
    // double-charge. Every `StandardCost` is >= 0, so the charge still bounds the
    // region (the never-starve property is preserved).
    //
    // ON for EVERY mode, RECURSION INCLUDED. A SELF-TAIL LOOP (S3b) and a NON-TAIL
    // RECURSION (Shape-1 / SCC) both charge PER BLOCK through their body exactly
    // like an acyclic region: each activation / iteration decrements `frame.fcalls`
    // by the `StandardCost` of the instructions on its TAKEN path -- the self/member
    // `Call` (cost 1) or the backedge `CallOnly` (cost 1) included -- so a branchy
    // or multi-call body bills only the executed arm, matching the interpreter's
    // per-instruction charge EXACTLY. The former flat `iter_cost`-per-member-call
    // charge (the recursion analogue of the discredited whole-body loop charge)
    // over-billed a multi-call / branchy recursive body and made the JIT's reduction
    // count diverge from the interpreter's -- a `process_info(reductions)` +
    // scheduler-fairness divergence that COMPOUNDED per activation. The self/member
    // `Call` arm and the `CallOnly` backedge arm now only CHECK the
    // (already-decremented) budget and unwind/yield or continue/loop. Every
    // activation charges >= 1 (the call's own cost), so the budget still bounds the
    // native recursion depth (never-starve). `emit_instrs` inherits `charge` into
    // inlined callees (which share this decision).
    let charge = true;

    // Emit the head region (inline instance 0, no continuation: a `Return` here
    // returns from the whole native region). `emit_instrs` recursively splices
    // inlinable local callees. `next_inst_id` hands each splice a fresh instance
    // id; `bif_scratch_count` stays unique across the whole region.
    let mut next_inst_id: u32 = 1;
    let mut bif_scratch_count: usize = 0;
    emit_instrs(
        &mut builder,
        &mut state,
        &helper_abi,
        jit_module,
        module,
        &label_map,
        native_map,
        ext,
        frame_ptr,
        ctx_ptr,
        zero,
        deopt_block,
        instrs,
        source_ips,
        None,
        0,
        &mut next_inst_id,
        &mut bif_scratch_count,
        self_loop,
        rec,
        y_depth,
        bif_table,
        charge,
        process_mode,
        &[],
    )?;

    // Deopt block.
    builder.switch_to_block(deopt_block);
    builder.seal_block(deopt_block);
    let dv = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
    builder.ins().return_(&[dv]);

    // Yield block (S3b). The per-block charge already decremented + stored
    // `frame.fcalls` (the spent budget) for this iteration's taken path before the
    // backedge branched here, so this just reports the yield. Unreachable for a
    // function without a self-tail backedge (DCE'd), but always well-formed
    // (sealed + terminated).
    builder.switch_to_block(yield_block);
    builder.seal_block(yield_block);
    let yv = builder.ins().iconst(I64, JITFRAME_YIELD as i64);
    builder.ins().return_(&[yv]);

    // Seal any remaining unsealed blocks (label blocks that were targets
    // of branches but never switched-to as the "current" block).
    builder.seal_all_blocks();
    builder.finalize();

    maybe_dump_clif(module, func_ir, func_id, &ctx.func);
    #[cfg(test)]
    assert_material_addresses_are_not_embedded(&ctx.func, &state.materials);
    #[cfg(test)]
    assert_helper_addresses_are_not_embedded(&ctx.func);

    Ok((state, ctx))
}

/// Lower and define one body without finalizing the backend or fetching an
/// executable address. Batches declare every function first and call this for
/// each body before one shared finalize.
#[allow(clippy::too_many_arguments)]
fn emit_body(
    module_backend: &mut impl Module,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    func_id: FuncId,
    bif_table: &BifTable,
    call_conv: Option<CallConv>,
    source_ips: Option<&[usize]>,
    process_mode: bool,
) -> Result<State, JitError> {
    let (state, mut context) = lower_body(
        module_backend,
        module,
        func_ir,
        instrs,
        native_map,
        ext,
        rec,
        y_depth,
        func_id,
        bif_table,
        call_conv,
        source_ips,
        process_mode,
    )?;
    define_shared_clif(module_backend, func_id, &mut context)?;
    Ok(state)
}

#[cfg(test)]
fn assert_material_addresses_are_not_embedded(
    function: &Function,
    materials: &MaterializationStore,
) {
    let addresses = materials.allocation_addresses_for_test();
    for block in function.layout.blocks() {
        for inst in function.layout.block_insts(block) {
            if let cranelift_codegen::ir::InstructionData::UnaryImm {
                opcode: cranelift_codegen::ir::Opcode::Iconst,
                imm,
            } = function.dfg.insts[inst]
            {
                let value = imm.bits() as usize;
                for address in &addresses {
                    assert_ne!(
                        value, *address,
                        "generated code embedded material address {value:#x} at {inst}"
                    );
                    assert_ne!(
                        value & !(LIT_FLAG as usize),
                        *address,
                        "generated code embedded flagged material address {value:#x} at {inst}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
fn assert_helper_addresses_are_not_embedded(function: &Function) {
    let addresses: Vec<usize> = crate::shims::runtime_helper_bindings()
        .iter()
        .map(|binding| binding.address())
        .collect();
    for block in function.layout.blocks() {
        for inst in function.layout.block_insts(block) {
            if let cranelift_codegen::ir::InstructionData::UnaryImm {
                opcode: cranelift_codegen::ir::Opcode::Iconst,
                imm,
            } = function.dfg.insts[inst]
            {
                assert!(
                    !addresses.contains(&(imm.bits() as usize)),
                    "generated code embedded a private runtime-helper address at {inst}"
                );
            }
        }
    }
}

const JIT_DUMP_ENV: &str = "DREAM_JIT_DUMP_DIR";
#[cfg(feature = "unsafe-jit")]
const JIT_DUMP_FALLBACK_MAX: usize = 64 * 1024;

fn jit_dump_dir() -> Option<PathBuf> {
    std::env::var_os(JIT_DUMP_ENV).map(PathBuf::from)
}

fn sanitize_dump_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "anon".to_owned()
    } else {
        out
    }
}

fn dump_base_name(module: &DreamModule, func_ir: &FunctionIr, func_id: FuncId) -> String {
    format!(
        "jit_{}_{}_{}_f{}",
        sanitize_dump_component(module.name.atom().as_str()),
        sanitize_dump_component(func_ir.name.atom().as_str()),
        func_ir.arity,
        func_id.as_u32()
    )
}

fn maybe_dump_clif(module: &DreamModule, func_ir: &FunctionIr, func_id: FuncId, func: &Function) {
    let Some(dir) = jit_dump_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let base = dump_base_name(module, func_ir, func_id);
    let path = dir.join(format!("{base}.clif"));
    let text = format!(
        "; DREAM JIT CLIF dump\n; module={}\n; function={}/{}\n; func_id={}\n{}\n",
        module.name.atom().as_str(),
        func_ir.name.atom().as_str(),
        func_ir.arity,
        func_id.as_u32(),
        func.display()
    );
    let _ = std::fs::write(path, text);
}

#[cfg(feature = "unsafe-jit")]
#[derive(Debug)]
struct JitDumpCodeInfo {
    addr: usize,
    size: usize,
    source: &'static str,
    symbol: Option<String>,
    truncated: bool,
}

#[cfg(feature = "unsafe-jit")]
fn perf_map_path() -> PathBuf {
    PathBuf::from(format!("/tmp/perf-{}.map", std::process::id()))
}

#[cfg(feature = "unsafe-jit")]
fn perf_map_entry_for_addr(addr: usize) -> Option<(usize, usize, String)> {
    let contents = std::fs::read_to_string(perf_map_path()).ok()?;
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let start = usize::from_str_radix(parts.next()?, 16).ok()?;
        let size = usize::from_str_radix(parts.next()?, 16).ok()?;
        let name = parts.next().unwrap_or("").to_owned();
        if addr >= start && addr < start.saturating_add(size) {
            return Some((start, size, name));
        }
    }
    None
}

#[cfg(feature = "unsafe-jit")]
fn executable_mapping_remaining(addr: usize) -> Option<usize> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let range = fields.next()?;
        let perms = fields.next().unwrap_or("");
        if !perms.contains('x') {
            continue;
        }
        let (start_hex, end_hex) = range.split_once('-')?;
        let start = usize::from_str_radix(start_hex, 16).ok()?;
        let end = usize::from_str_radix(end_hex, 16).ok()?;
        if addr >= start && addr < end {
            return Some(end.saturating_sub(addr));
        }
    }
    None
}

#[cfg(feature = "unsafe-jit")]
fn finalized_code_info(addr: usize) -> Option<JitDumpCodeInfo> {
    if let Some((start, size, symbol)) = perf_map_entry_for_addr(addr) {
        let offset = addr.saturating_sub(start);
        return Some(JitDumpCodeInfo {
            addr,
            size: size.saturating_sub(offset),
            source: "perf-map",
            symbol: Some(symbol),
            truncated: false,
        });
    }

    let remaining = executable_mapping_remaining(addr)?;
    Some(JitDumpCodeInfo {
        addr,
        size: remaining.min(JIT_DUMP_FALLBACK_MAX),
        source: "proc-maps",
        symbol: None,
        truncated: remaining > JIT_DUMP_FALLBACK_MAX,
    })
}

#[cfg(feature = "unsafe-jit")]
fn dump_code_metadata(
    path: &Path,
    bin_path: &Path,
    module: &DreamModule,
    func_ir: &FunctionIr,
    func_id: FuncId,
    info: &JitDumpCodeInfo,
) {
    let symbol = info.symbol.as_deref().unwrap_or("");
    let text = format!(
        "module: {}\nfunction: {}\narity: {}\nfunc_id: {}\naddress_hex: {:#x}\nsize_hex: {:#x}\nsize_decimal: {}\nsize_source: {}\nperf_symbol: {}\ntruncated: {}\ndisassemble: objdump -D -b binary -m i386:x86-64 -M intel {}\n",
        module.name.atom().as_str(),
        func_ir.name.atom().as_str(),
        func_ir.arity,
        func_id.as_u32(),
        info.addr,
        info.size,
        info.size,
        info.source,
        symbol,
        info.truncated,
        bin_path.display()
    );
    let _ = std::fs::write(path, text);
}

#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
fn maybe_dump_finalized_code(
    module: &DreamModule,
    func_ir: &FunctionIr,
    func_id: FuncId,
    code_ptr: *const u8,
) {
    let Some(dir) = jit_dump_dir() else {
        return;
    };
    let Some(info) = finalized_code_info(code_ptr as usize) else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let base = dump_base_name(module, func_ir, func_id);
    let bin_path = dir.join(format!("{base}.bin"));
    let meta_path = dir.join(format!("{base}.meta"));
    let bytes = unsafe {
        // SAFETY: `code_ptr` is a finalized Cranelift entry point owned by the
        // live JIT module. `finalized_code_info` bounds the diagnostic read by
        // Cranelift's perf-map size when present, otherwise by the executable
        // VMA remaining length capped to `JIT_DUMP_FALLBACK_MAX`.
        std::slice::from_raw_parts(code_ptr, info.size)
    };
    let _ = std::fs::write(&bin_path, bytes);
    dump_code_metadata(&meta_path, &bin_path, module, func_ir, func_id, &info);
}

#[cfg(not(feature = "unsafe-jit"))]
fn maybe_dump_finalized_code(
    _module: &DreamModule,
    _func_ir: &FunctionIr,
    _func_id: FuncId,
    _code_ptr: *const u8,
) {
}

/// Process-global namespace sequence for JIT compilation batches.
///
/// A `JITModule` interns names for the compiler's whole lifetime. Reusing an
/// artifact-local deterministic name after reload would therefore merge the
/// declaration and make the second definition fail with `DuplicateDefinition`.
/// Each JIT batch gets a fresh namespace; persistent artifact identity never
/// contains this counter.
static JIT_SYMBOL_NAMESPACE_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct JitSymbolNamespace(u64);

impl JitSymbolNamespace {
    fn fresh() -> Self {
        Self(JIT_SYMBOL_NAMESPACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    fn function_name(self, function: NativeFunctionIdentity) -> String {
        format!(
            "dream_jit_f01_n{:016x}_e{:08x}_r{:02x}",
            self.0,
            function.entry_label(),
            function.role().code()
        )
    }
}

/// Backend-selected symbol namespace for one closed native definition graph.
///
/// The JIT variant remains process-unique so its long-lived module can compile
/// the same BEAM generation repeatedly. The artifact variant is stable and
/// value-derived; constructing it neither declares nor emits an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeSymbolNamespace {
    Jit(JitSymbolNamespace),
    Artifact(ArtifactKeyDigest),
}

impl NativeSymbolNamespace {
    fn function_name(self, function: NativeFunctionIdentity) -> String {
        match self {
            Self::Jit(namespace) => namespace.function_name(function),
            Self::Artifact(artifact) => {
                ArtifactFunctionSymbol::new(artifact, function).linker_name()
            }
        }
    }
}

/// Declare a native function with a symbol supplied by the backend adapter.
///
/// The declaration mechanism is backend-neutral. The JIT supplies a
/// process-unique name through [`declare_jit_function`]; a future object
/// adapter can supply
/// [`dreamvm_native_code::ArtifactFunctionSymbol::linker_name`] without
/// changing signature construction or definition lowering.
fn declare_native_function(
    module_backend: &mut impl Module,
    symbol_name: &str,
    linkage: Linkage,
    call_conv: Option<CallConv>,
) -> Result<FuncId, cranelift_module::ModuleError> {
    let signature = main_sig(module_backend, call_conv);
    module_backend.declare_function(symbol_name, linkage, &signature)
}

fn declare_jit_function(
    module_backend: &mut impl Module,
    namespace: JitSymbolNamespace,
    func_ir: &FunctionIr,
    role: NativeFunctionRole,
    call_conv: Option<CallConv>,
) -> Result<FuncId, JitError> {
    let function = NativeFunctionIdentity::new(func_ir.entry.0, role);
    declare_jit_function_identity(module_backend, namespace, function, call_conv)
}

fn declare_jit_function_identity(
    module_backend: &mut impl Module,
    namespace: JitSymbolNamespace,
    function: NativeFunctionIdentity,
    call_conv: Option<CallConv>,
) -> Result<FuncId, JitError> {
    let symbol_name = NativeSymbolNamespace::Jit(namespace).function_name(function);
    Ok(declare_native_function(
        module_backend,
        &symbol_name,
        Linkage::Local,
        call_conv,
    )?)
}

fn emit_main_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
) -> Result<(), JitError> {
    let mut ctx = lower_main_wrapper(jit_module, wrapper_id, body_id);
    define_shared_clif(jit_module, wrapper_id, &mut ctx)?;
    Ok(())
}

fn lower_main_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, wrapper_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let body_ctx = load_local_context(&mut builder, ctx_ptr, 0);
    let fref = jit_module.declare_func_in_func(body_id, builder.func);
    let call = builder.ins().call(fref, &[frame_ptr, body_ctx]);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();

    #[cfg(test)]
    assert_helper_addresses_are_not_embedded(&ctx.func);

    ctx
}

fn emit_entry_label_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
    entry_label: u32,
) -> Result<(), JitError> {
    let mut ctx = lower_entry_label_wrapper(jit_module, wrapper_id, body_id, entry_label);
    define_shared_clif(jit_module, wrapper_id, &mut ctx)?;
    Ok(())
}

fn lower_entry_label_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
    entry_label: u32,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, wrapper_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let select_entry = builder.create_block();
    let call_body = builder.create_block();
    let current = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, ENTRY_LABEL_OFFSET);
    let initial_entry = builder.ins().icmp_imm(IntCC::Equal, current, 0);
    builder
        .ins()
        .brif(initial_entry, select_entry, &[], call_body, &[]);

    builder.switch_to_block(select_entry);
    builder.seal_block(select_entry);
    let selected = builder.ins().iconst(I64, i64::from(entry_label));
    builder.ins().store(
        MemFlagsData::trusted(),
        selected,
        frame_ptr,
        ENTRY_LABEL_OFFSET,
    );
    builder.ins().jump(call_body, &[]);

    builder.switch_to_block(call_body);
    builder.seal_block(call_body);
    let body_ctx = load_local_context(&mut builder, ctx_ptr, 0);
    let fref = jit_module.declare_func_in_func(body_id, builder.func);
    let call = builder.ins().call(fref, &[frame_ptr, body_ctx]);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();

    ctx
}

/// Submit one fully constructed CLIF definition through the shared module seam.
///
/// Every current JIT body and wrapper, plus every static artifact definition,
/// crosses this seam. Backend adapters own configuration, relocations,
/// finalization, and output validation; those products need not have identical
/// machine bytes.
fn define_shared_clif(
    module_backend: &mut impl Module,
    func_id: FuncId,
    context: &mut Context,
) -> Result<(), JitError> {
    #[cfg(test)]
    capture_shared_clif(&context.func);
    module_backend.define_function(func_id, context)?;
    module_backend.clear_context(context);
    Ok(())
}

#[cfg(test)]
thread_local! {
    static SHARED_CLIF_CAPTURE: std::cell::RefCell<Option<Vec<String>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
fn capture_shared_clif(function: &Function) {
    SHARED_CLIF_CAPTURE.with(|capture| {
        if let Some(definitions) = capture.borrow_mut().as_mut() {
            definitions.push(function.display().to_string());
        }
    });
}

#[cfg(test)]
fn with_shared_clif_capture<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
    SHARED_CLIF_CAPTURE.with(|capture| {
        assert!(
            capture.borrow_mut().replace(Vec::new()).is_none(),
            "CLIF capture cannot be nested"
        );
    });
    let result = run();
    let definitions = SHARED_CLIF_CAPTURE.with(|capture| {
        capture
            .borrow_mut()
            .take()
            .expect("CLIF capture must remain active")
    });
    (result, definitions)
}

/// Run `JITModule::finalize_definitions`, converting any backend panic into a
/// typed [`JitError::FinalizePanicked`].
///
/// Cranelift's relocation pass panics via `unwrap()` instead of returning an
/// error when a relocation cannot be applied. The known instance -- the
/// x86_64 PC-rel32 overflow between independently-mmapped JIT functions --
/// is structurally closed by the contiguous arena reservation in
/// [`JitCompiler::new`], but a finalize panic remains a placement or backend
/// failure outside DREAM's control, not an invariant violation: a typed error
/// here lets the JIT hook degrade the affected function to interpreter-only
/// (the existing `Err(_) => interpreter_only` arm), preserving correctness
/// instead of crashing the VM. See `JitError::FinalizePanicked` and ADR 0008
/// (BEAM behaviour must match C BEAM on the same input).
///
/// The `CaughtDispatch` guard (P6) tells the daemon panic hook to stay quiet
/// for a panic the JIT is about to isolate, the same contract the `#[bif]`
/// dispatch and `RustProcessHost::drive` catch sites use.
fn finalize_definitions_checked(jit_module: &mut JITModule) -> Result<(), JitError> {
    let _guard = dreamvm_resources::CaughtDispatch::new();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        jit_module.finalize_definitions()
    })) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(module_err)) => Err(JitError::Module(module_err)),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&'static str>().copied())
                .unwrap_or("<non-string panic payload>");
            Err(JitError::FinalizePanicked {
                message: message.to_owned(),
            })
        }
    }
}

/// True iff this is the narrow static BIF call shape the JIT can lower directly.
fn is_static_append_call_ext(instr: &Instruction) -> bool {
    let Instruction::CallExt { arity, dest } = instr else {
        return false;
    };
    *arity == 2
        && dest.arity == 2
        && dest.bif_ref().is_some()
        && dest.module.atom().as_str() == "erlang"
        && dest.function.atom().as_str() == "++"
}

/// True for a `call_ext` / `call_ext_only` to `erlang:error/1` or
/// `erlang:nif_error/1` -- a never-returning single-shot call-out (W3b). The
/// call can ONLY raise, so it is admitted and lowered as an unconditional jump
/// to `deopt_block`: the interpreter re-runs the faulting op (leaf: from the
/// entry args; recursion: from the unwind resume-ip) and raises the exact OTP
/// exception. The call terminates its block -- nothing after it is reachable
/// (like `raise`). This unlocks the large class of compiler-generated
/// list-comprehension / `fun` helpers whose sole cross-module call is the cold
/// `erlang:error(bad_generator)`-style error tail. A user cannot shadow the
/// `erlang` builtins, so module+function+arity uniquely identifies the pair.
fn is_never_returning_error_call(instr: &Instruction) -> bool {
    let dest = match instr {
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest,
        _ => return false,
    };
    dest.arity == 1
        && dest.module.atom().as_str() == "erlang"
        && matches!(dest.function.atom().as_str(), "error" | "nif_error")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StaticAppendNilRhsWindow {
    src_x: usize,
    cacheable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StaticAppendNilRhsFrameWindow {
    append_src_x: usize,
    end: usize,
}

fn static_append_nil_rhs_window(
    instrs: &[Instruction],
    idx: usize,
) -> Option<StaticAppendNilRhsWindow> {
    let end = idx.checked_add(4)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(_)),
        dst: Register::X(0),
    } = instrs.get(end)?
    else {
        return None;
    };

    let [
        Instruction::Move {
            src: Operand::Register(Register::X(src_x)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(rhs),
            dst: Register::X(1),
        },
        append,
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(dst_x),
        },
    ] = instrs.get(idx..end)?
    else {
        return None;
    };

    if src_x != dst_x || !rhs.is_nil() || !is_static_append_call_ext(append) {
        return None;
    }

    let src_x = *src_x as usize;
    Some(StaticAppendNilRhsWindow {
        src_x,
        cacheable: append_nil_rhs_source_invariant(instrs, idx, end, src_x),
    })
}

fn static_append_nil_rhs_frame_window(
    instrs: &[Instruction],
    idx: usize,
    self_loop_label: u32,
    self_loop_arity: u32,
) -> Option<StaticAppendNilRhsFrameWindow> {
    let append_idx = idx.checked_add(2)?;
    let restore_idx = idx.checked_add(6)?;
    let deallocate_idx = idx.checked_add(7)?;
    let call_idx = idx.checked_add(8)?;
    let [
        Instruction::Allocate { stack_need: 1, .. },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
    ] = instrs.get(idx..append_idx)?
    else {
        return None;
    };
    let append = static_append_nil_rhs_window(instrs, append_idx)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(0)),
        dst: Register::X(0),
    } = instrs.get(restore_idx)?
    else {
        return None;
    };
    let Instruction::Deallocate { n: 1 } = instrs.get(deallocate_idx)? else {
        return None;
    };
    let Instruction::CallOnly { arity, label } = instrs.get(call_idx)? else {
        return None;
    };

    (append.cacheable && *arity == self_loop_arity && label.0 == self_loop_label).then_some(
        StaticAppendNilRhsFrameWindow {
            append_src_x: append.src_x,
            end: call_idx,
        },
    )
}

fn append_nil_rhs_source_invariant(
    instrs: &[Instruction],
    window_start: usize,
    window_end: usize,
    src_x: usize,
) -> bool {
    if src_x == 0 {
        return false;
    }

    instrs.iter().enumerate().all(|(idx, instr)| {
        (idx >= window_start && idx < window_end) || !instruction_writes_x(instr, src_x)
    })
}

fn instruction_writes_x(instr: &Instruction, x: usize) -> bool {
    fn reg_is_x(reg: &Register, x: usize) -> bool {
        matches!(reg, Register::X(n) if *n as usize == x)
    }

    match instr {
        Instruction::Move { dst, .. }
        | Instruction::GcBif2 { dst, .. }
        | Instruction::GcBif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif2 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::BsStartMatch3 { dst, .. }
        | Instruction::BsStartMatch4 { dst, .. }
        | Instruction::LoopRec { dst, .. } => reg_is_x(dst, x),
        Instruction::GetRecordElements { elements, .. } => {
            elements.iter().any(|(_, dst)| reg_is_x(dst, x))
        }
        // bs_match extracts fields into the per-command destination registers.
        Instruction::BsMatch { commands, .. } => commands
            .iter()
            .filter_map(bs_command_dst)
            .any(|dst| reg_is_x(&dst, x)),
        Instruction::Swap { a, b } => reg_is_x(a, x) || reg_is_x(b, x),
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::NifStartBifIntercept { .. }
        | Instruction::Send => true,
        _ => false,
    }
}

fn summarize_ext_raw_fixnum(
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Option<ExtRawFixnumOp> {
    let mut raw = None;
    let mut returned = false;
    let mut reduction_cost = 0u32;

    for instr in instrs {
        if returned {
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::TestHeap { .. } => {
                    continue;
                }
                _ => return None,
            }
        }
        reduction_cost += StandardCost::cost(instr);

        match instr {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::TestHeap { .. }
            | Instruction::IsInteger { .. } => {}
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. } => {
                if raw.is_some() {
                    return None;
                }
                let op = bif_table.int_fast_op(*bif)?;
                if !matches!(op, IntFastOp::Add | IntFastOp::Sub | IntFastOp::Mul) {
                    return None;
                }
                let a_x = fixnum_x_operand(a)?;
                let b_x = fixnum_x_operand(b)?;
                let Register::X(dst_x) = dst else {
                    return None;
                };
                raw = Some(ExtRawFixnumOp {
                    op,
                    a_x,
                    b_x,
                    dst_x: *dst_x as usize,
                    reduction_cost: 0,
                });
            }
            Instruction::Return => {
                returned = true;
            }
            _ => return None,
        }
    }

    let mut raw = returned.then_some(raw).flatten()?;
    raw.reduction_cost = reduction_cost.try_into().ok()?;
    Some(raw)
}

fn fixnum_x_operand(op: &Operand) -> Option<usize> {
    match classify_fixnum_operand(op)? {
        FixnumOperand::XReg(i) => Some(i),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ListFilterRemNeZeroPlan {
    cost_pack: u64,
}

fn list_filter_rem_ne_zero_plan(
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Option<ListFilterRemNeZeroPlan> {
    if instrs.len() < 17 {
        return None;
    }

    let loop_label = match instrs.first()? {
        Instruction::Label { n } if *n == func_ir.entry.0 => *n,
        _ => return None,
    };

    let (fail_to_nil, fail_to_skip) = match (
        instrs.get(1)?,
        instrs.get(2)?,
        instrs.get(3)?,
        instrs.get(4)?,
    ) {
        (
            Instruction::IsNonemptyList {
                fail,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::GetList {
                src: Operand::Register(Register::X(0)),
                hd: Register::X(2),
                tl: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: rem_fail,
                bif,
                a: Operand::Register(Register::X(2)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(3),
                ..
            },
            Instruction::IsNeExact {
                fail: ne_fail,
                a: Operand::Register(Register::X(3)),
                b: Operand::Literal(zero),
            },
        ) if zero == &Term::int(0)
            && *rem_fail == *ne_fail
            && matches!(bif_table.int_fast_op(*bif), Some(IntFastOp::Rem)) =>
        {
            (*fail, *ne_fail)
        }
        _ => return None,
    };

    match (
        instrs.get(5)?,
        instrs.get(6)?,
        instrs.get(7)?,
        instrs.get(8)?,
        instrs.get(9)?,
        instrs.get(10)?,
        instrs.get(11)?,
    ) {
        (
            Instruction::Allocate { stack_need: 1, .. },
            Instruction::Move {
                src: Operand::Register(Register::X(2)),
                dst: Register::Y(0),
            },
            Instruction::Call { arity: 2, label },
            Instruction::TestHeap {
                heap_need: 2,
                live: 1,
            },
            Instruction::PutList {
                head: Operand::Register(Register::Y(0)),
                tail: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ) if label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(12)?, instrs.get(13)?) {
        (Instruction::Label { n }, Instruction::CallOnly { arity: 2, label })
            if *n == fail_to_skip.0 && label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(14)?, instrs.get(15)?, instrs.get(16)?) {
        (
            Instruction::Label { n },
            Instruction::IsNil {
                fail: _,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Return,
        ) if *n == fail_to_nil.0 => {}
        _ => return None,
    }

    Some(ListFilterRemNeZeroPlan {
        cost_pack: pack_list_filter_costs(instrs)?,
    })
}

fn pack_list_filter_costs(instrs: &[Instruction]) -> Option<u64> {
    fn sum_cost(instrs: &[Instruction]) -> Option<u16> {
        let total: u32 = instrs.iter().map(StandardCost::cost).sum();
        u16::try_from(total).ok()
    }

    let prefix = sum_cost(instrs.get(0..5)?)?;
    let kept_tail = sum_cost(instrs.get(5..12)?)?;
    let skip_tail = sum_cost(instrs.get(12..14)?)?;
    let nil = sum_cost(instrs.get(14..17)?)?;

    Some(
        u64::from(prefix)
            | (u64::from(kept_tail) << 16)
            | (u64::from(skip_tail) << 32)
            | (u64::from(nil) << 48),
    )
}

fn compile_list_filter_rem_ne_zero(
    jit_module: &mut JITModule,
    module: &DreamModule,
    func_ir: &FunctionIr,
    plan: ListFilterRemNeZeroPlan,
) -> Result<CompiledFunction, JitError> {
    let namespace = JitSymbolNamespace::fresh();
    let func_id = declare_jit_function(
        jit_module,
        namespace,
        func_ir,
        NativeFunctionRole::Entry,
        None,
    )?;
    emit_list_filter_rem_ne_zero(jit_module, func_id, plan)?;
    finalize_definitions_checked(jit_module)?;
    let code_ptr = jit_module.get_finalized_function(func_id);
    maybe_dump_finalized_code(module, func_ir, func_id, code_ptr);

    Ok(publish_compiled(CompiledFunction {
        code_ptr,
        func_id,
        name: func_ir.name.clone(),
        arity: func_ir.arity,
        _native_callees: Vec::new(),
        recursive: false,
        process_aware: false,
        scc_group: Vec::new(),
        has_ext_calls: false,
        ext_callable: false,
        raw_ext_fixnum: None,
        native_resume_code_ptr: None,
        native_resume_binding: None,
        native_recursion_sites: Arc::from(Vec::<NativeRecursionSite>::new()),
        code_binding: Arc::new(CodeBinding::inert()),
        native_target: None,
    }))
}

/// Declare and define the list-filter specialization without finalizing a
/// backend or asking it for an executable address.
fn emit_list_filter_rem_ne_zero(
    jit_module: &mut impl Module,
    func_id: FuncId,
    plan: ListFilterRemNeZeroPlan,
) -> Result<(), JitError> {
    let mut ctx = lower_list_filter_rem_ne_zero(jit_module, func_id, plan);
    define_shared_clif(jit_module, func_id, &mut ctx)?;
    Ok(())
}

fn lower_list_filter_rem_ne_zero(
    jit_module: &mut impl Module,
    func_id: FuncId,
    plan: ListFilterRemNeZeroPlan,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, func_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let helper_abi = HelperCallAbi {
        signature: builder.import_signature(helper_sig(jit_module)),
    };
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);
    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let list_x = builder.ins().iconst(I64, 0);
    let divisor_x = builder.ins().iconst(I64, 1);
    let cost_pack = builder.ins().iconst(I64, plan.cost_pack as i64);
    let status = emit_helper_call(
        &mut builder,
        &helper_abi,
        NativeHelper::FilterRemNeZero,
        [frame_ptr, ctx_ptr, list_x, divisor_x, cost_pack],
    );
    builder.ins().return_(&[status]);
    builder.finalize();

    ctx
}

fn has_self_tail_backedge(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    let (s, e) = function_instruction_range(module, func_ir);
    module.instructions[s..e].iter().any(|instr| {
        matches!(
            instr,
            Instruction::CallOnly { label, arity }
                if label.0 == func_ir.entry.0 && *arity == func_ir.arity
        )
    })
}

#[cfg(feature = "unsafe-jit")]
pub(super) fn static_entry_ext_callable(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    !has_self_tail_backedge(module, func_ir) && region_module_agnostic(module, func_ir)
}

/// Compile ONE non-recursion function (a leaf, or an S3a-inline / S3d-native
/// region). Recursion (self OR mutual) goes through [`compile_scc`] instead.
fn compile_one(
    jit_module: &mut JITModule,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_plan: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<CompiledFunction, JitError> {
    let ext = ExtCallCtx::default();
    compile_one_ext(
        jit_module,
        module,
        func_ir,
        instrs,
        native_plan,
        &ext,
        false,
        bif_table,
    )
}

fn compile_process_one(
    jit_module: &mut JITModule,
    module: &DreamModule,
    func_ir: &FunctionIr,
    start_ip: usize,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Result<CompiledFunction, JitError> {
    let y_depth = process_region_admit(func_ir, instrs, bif_table)
        .map_err(|name| JitError::UnsupportedOpcode { name })?;
    let source_ips: Vec<usize> = (start_ip..start_ip + instrs.len()).collect();
    let empty_native = JitNativeCalleePlan::default();
    let empty_ext = ExtCallCtx::default();
    let func_id = declare_jit_function(
        jit_module,
        JitSymbolNamespace::fresh(),
        func_ir,
        NativeFunctionRole::Entry,
        None,
    )?;
    let state = emit_body(
        jit_module,
        module,
        func_ir,
        instrs,
        &empty_native.edges,
        &empty_ext,
        None,
        &y_depth,
        func_id,
        bif_table,
        None,
        Some(&source_ips),
        true,
    )?;
    finalize_definitions_checked(jit_module)?;
    let code_ptr = jit_module.get_finalized_function(func_id);
    maybe_dump_finalized_code(module, func_ir, func_id, code_ptr);

    let code_binding = CodeBinding::batch(vec![CodeBindingSpec {
        epoch_owner: None,
        slot_owners: Vec::new(),
        materials: state.materials,
        local_contexts: Vec::new(),
    }])
    .pop()
    .expect("single process body has one binding");
    Ok(publish_compiled(CompiledFunction {
        code_ptr,
        func_id,
        name: func_ir.name.clone(),
        arity: func_ir.arity,
        _native_callees: Vec::new(),
        recursive: false,
        process_aware: true,
        scc_group: Vec::new(),
        has_ext_calls: false,
        ext_callable: false,
        raw_ext_fixnum: None,
        native_resume_code_ptr: None,
        native_resume_binding: None,
        native_recursion_sites: Arc::from(Vec::<NativeRecursionSite>::new()),
        code_binding,
        native_target: None,
    }))
}

/// Compile ONE non-recursion function, threading a cross-module `ext` context.
///
/// Generalises [`compile_one`]: `ext_caller = true` (a mixed / pure-leaf
/// cross-module caller) tolerates head-level `CallExt`/`CallExtOnly` in the
/// pre-scan and threads `ext` into `emit_body` so those sites lower to
/// epoch-guarded native calls; `false` (the shipped same-module path) rejects
/// every cross-module call. `has_ext_calls` is set from the non-empty `ext.slots`
/// -- true iff this region actually native-lowered a cross-module call, which
/// drives the deopt reinterpret (re-run with the process `module_table`).
#[allow(clippy::too_many_arguments)]
fn compile_one_ext(
    jit_module: &mut JITModule,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_plan: &JitNativeCalleePlan,
    ext: &ExtCallCtx,
    ext_caller: bool,
    bif_table: &BifTable,
) -> Result<CompiledFunction, JitError> {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    // The S3d native-call set for THIS function (labels the caller already
    // validated + compiled as separate functions; their `FuncId`s are in
    // `native_map`). The pre-scan and the emitter treat these as native calls.
    let native: HashSet<u32> = native_plan.edges.keys().copied().collect();

    // Region pre-scan BEFORE allocating Cranelift resources: `region_inlinable`
    // rejects any op the leaf / S3a path cannot lower (keeping the head
    // interpreter-only -- no partial regions). The leaf path carries no
    // per-instruction Y-depth (unwind spilling is recursion-only). `ext_caller`
    // tolerates head-level cross-module calls (lowered via `ext`).
    let mut inline_stack = vec![(func_ir.name.clone(), func_ir.arity)];
    let mut budget = s3_inline_budget();
    if let Err(name) = region_inlinable(
        module,
        &label_map,
        instrs,
        &mut inline_stack,
        &mut budget,
        &native,
        false,
        ext_caller,
        bif_table,
    ) {
        return Err(JitError::UnsupportedOpcode { name });
    }
    let y_depth = leaf_y_depth(instrs).map_err(|name| JitError::UnsupportedOpcode { name })?;

    let func_id = declare_jit_function(
        jit_module,
        JitSymbolNamespace::fresh(),
        func_ir,
        NativeFunctionRole::Entry,
        None,
    )?;
    let (start_ip, _) = function_instruction_range(module, func_ir);
    let source_ips: Vec<usize> = (start_ip..start_ip + instrs.len()).collect();
    let state = emit_body(
        jit_module,
        module,
        func_ir,
        instrs,
        &native_plan.edges,
        ext,
        None,
        &y_depth,
        func_id,
        bif_table,
        None,
        Some(&source_ips),
        false,
    )?;
    finalize_definitions_checked(jit_module)?;
    let code_ptr = jit_module.get_finalized_function(func_id);
    maybe_dump_finalized_code(module, func_ir, func_id, code_ptr);

    let code_binding = CodeBinding::batch(vec![
        ext.code_binding_spec(state.materials, native_context_bindings(native_plan)),
    ])
    .pop()
    .expect("single emitted body has one code binding");
    Ok(publish_compiled(CompiledFunction {
        code_ptr,
        func_id,
        name: func_ir.name.clone(),
        arity: func_ir.arity,
        _native_callees: Vec::new(),
        recursive: false,
        process_aware: false,
        scc_group: Vec::new(),
        has_ext_calls: !ext.slots.is_empty(),
        ext_callable: false,
        raw_ext_fixnum: summarize_ext_raw_fixnum(instrs, bif_table),
        native_resume_code_ptr: None,
        native_resume_binding: None,
        native_recursion_sites: Arc::from(Vec::<NativeRecursionSite>::new()),
        code_binding,
        native_target: None,
    }))
}

/// Batch-compile a recursion SCC (increment 2; `|S|=1` self-recursion is the
/// natural special case). DECLARE every member's `FuncId` first, then DEFINE each
/// body -- a member-call lowers to a native call to the (already-declared)
/// member `FuncId`, unwinding on budget/burst/spec-miss exactly like increment
/// 1's self-call. Finalize ONCE for the whole batch. Returns one
/// `CompiledFunction` per member, ENTRY FIRST (matching `members`' order), each
/// marked `recursive: true` and carrying the whole SCC's `scc_group` so the hook
/// demotes the set together. Each member selects its OWN context within the
/// batch binding group; the caller gives each member its own cache entry while
/// the group retains all member contexts until the set is demoted atomically.
fn compile_scc(
    jit_module: &mut JITModule,
    module: &DreamModule,
    members: &[SccMember],
    extern_natives: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<Vec<CompiledFunction>, JitError> {
    // Diagnostic: count one batch compile per SCC (self / mutual / tail-cycle).
    RECURSIVE_SCC_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tail_return_calls = members.iter().all(|m| m.cache_guarded_x_operands);
    if tail_return_calls && fused_tail_cycle_admitted(module, members) {
        return compile_fused_tail_scc(jit_module, module, members, extern_natives, bif_table);
    }
    if !tail_return_calls && fused_non_tail_scc_admitted(module, members) {
        return compile_fused_non_tail_scc(jit_module, module, members, extern_natives, bif_table);
    }
    // 1. Declare every member's `FuncId` first (so a cross-member call has a
    //    target to reference) and build the shared member map used by every
    //    member's recursion codegen: entry label -> (FuncId, arity).
    let mut member_map: HashMap<u32, (FuncId, u32, usize)> = HashMap::new();
    let mut entry_func_ids: Vec<FuncId> = Vec::with_capacity(members.len());
    let mut body_func_ids: Vec<FuncId> = Vec::with_capacity(members.len());
    let namespace = JitSymbolNamespace::fresh();
    for (member_index, m) in members.iter().enumerate() {
        let (entry_fid, body_fid) = if tail_return_calls {
            let body_fid = declare_jit_function(
                jit_module,
                namespace,
                &m.func_ir,
                NativeFunctionRole::TailBody,
                Some(CallConv::Tail),
            )?;
            let entry_fid = declare_jit_function(
                jit_module,
                namespace,
                &m.func_ir,
                NativeFunctionRole::TailEntry,
                None,
            )?;
            (entry_fid, body_fid)
        } else {
            let fid = declare_jit_function(
                jit_module,
                namespace,
                &m.func_ir,
                NativeFunctionRole::Entry,
                None,
            )?;
            (fid, fid)
        };
        entry_func_ids.push(entry_fid);
        body_func_ids.push(body_fid);
        member_map.insert(
            m.func_ir.entry.0,
            (
                body_fid,
                m.func_ir.arity,
                extern_natives.edges.len() + member_index,
            ),
        );
    }
    let member_map = Arc::new(member_map);
    let empty_ext = ExtCallCtx::default();

    // The whole SCC's identity, for set-wide demotion (entry first).
    let scc_group: Vec<(AtomIndex, u32)> = members
        .iter()
        .map(|m| (m.func_ir.name.clone(), m.func_ir.arity))
        .collect();

    // 2. Define each member body against the shared member map.
    let mut states: Vec<State> = Vec::with_capacity(members.len());
    for (m, &fid) in members.iter().zip(body_func_ids.iter()) {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        let instrs = &module.instructions[s..e];
        let rec = RecursionCtx {
            members: Arc::clone(&member_map),
            base_ip: s,
            cache_guarded_x_operands: m.cache_guarded_x_operands,
            tail_return_calls,
            fused_tail_labels: Arc::new(HashSet::new()),
            fused_call_labels: Arc::new(HashSet::new()),
            fused_entry_labels: Arc::new(Vec::new()),
            typed_hot_state: false,
        };
        let state = emit_body(
            jit_module,
            module,
            &m.func_ir,
            instrs,
            &extern_natives.edges,
            &empty_ext,
            Some(rec),
            &m.y_depth,
            fid,
            bif_table,
            tail_return_calls.then_some(CallConv::Tail),
            None,
            false,
        )?;
        states.push(state);
    }
    if tail_return_calls {
        for (&entry_fid, &body_fid) in entry_func_ids.iter().zip(body_func_ids.iter()) {
            emit_main_wrapper(jit_module, entry_fid, body_fid)?;
        }
    }

    // 3. Finalize ONCE, then fetch every member's code pointer.
    finalize_definitions_checked(jit_module)?;

    for ((m, &entry_fid), &fid) in members
        .iter()
        .zip(entry_func_ids.iter())
        .zip(body_func_ids.iter())
    {
        if entry_fid != fid {
            let code_ptr = jit_module.get_finalized_function(fid);
            maybe_dump_finalized_code(module, &m.func_ir, fid, code_ptr);
        }
    }

    let mut binding_specs: Vec<CodeBindingSpec> = states
        .into_iter()
        .map(|state| CodeBindingSpec {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials: state.materials,
            local_contexts: scc_context_bindings(extern_natives, members.len()),
        })
        .collect();
    if tail_return_calls {
        binding_specs.extend((0..members.len()).map(|member_index| CodeBindingSpec {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials: MaterializationStore::default(),
            local_contexts: vec![LocalContextBinding::Group(member_index)],
        }));
    }
    let bindings = CodeBinding::batch(binding_specs);

    let mut compiled = Vec::with_capacity(members.len());
    for (member_index, (m, &fid)) in members.iter().zip(entry_func_ids.iter()).enumerate() {
        let code_ptr = jit_module.get_finalized_function(fid);
        maybe_dump_finalized_code(module, &m.func_ir, fid, code_ptr);
        let binding_index = if tail_return_calls {
            members.len() + member_index
        } else {
            member_index
        };
        compiled.push(publish_compiled(CompiledFunction {
            code_ptr,
            func_id: fid,
            name: m.func_ir.name.clone(),
            arity: m.func_ir.arity,
            _native_callees: Vec::new(),
            recursive: true,
            process_aware: false,
            scc_group: scc_group.clone(),
            has_ext_calls: false,
            ext_callable: false,
            raw_ext_fixnum: None,
            native_resume_code_ptr: None,
            native_resume_binding: None,
            native_recursion_sites: Arc::from(Vec::<NativeRecursionSite>::new()),
            code_binding: Arc::clone(&bindings[binding_index]),
            native_target: None,
        }));
    }
    Ok(compiled)
}

fn fused_tail_cycle_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    if members.len() != 2 {
        return false;
    }

    let label_arities: HashMap<u32, u32> = members
        .iter()
        .map(|m| (m.func_ir.entry.0, m.func_ir.arity))
        .collect();
    let common_arity = members[0].func_ir.arity;
    if members.iter().any(|m| m.func_ir.arity != common_arity) {
        return false;
    }

    let mut seen_labels = HashSet::new();
    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        let mut saw_member_tail = false;
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Label { n } => {
                    if !seen_labels.insert(*n) {
                        return false;
                    }
                }
                Instruction::Call { .. } => return false,
                Instruction::CallOnly { label, arity } => {
                    if label_arities.get(&label.0).copied() != Some(*arity) {
                        return false;
                    }
                    saw_member_tail = true;
                }
                _ => {}
            }
        }
        if !saw_member_tail {
            return false;
        }
    }

    true
}

fn fused_non_tail_scc_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Call { label, .. } if member_labels.contains(&label.0) => {
                    saw_member_call = true;
                }
                Instruction::CallOnly { label, .. } if member_labels.contains(&label.0) => {
                    return false;
                }
                _ => {}
            }
        }
    }

    saw_member_call
}

fn fused_non_tail_typed_hot_admitted(
    module: &DreamModule,
    members: &[SccMember],
    bif_table: &BifTable,
) -> bool {
    if members.iter().any(|m| m.func_ir.arity != 1) {
        return false;
    }

    let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::TestHeap { .. }
                | Instruction::Return => {}
                Instruction::SelectVal { src, cases, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0)))
                        || small_int_select_cases(cases).is_none()
                    {
                        return false;
                    }
                }
                Instruction::IsInteger { src, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0))) {
                        return false;
                    }
                }
                Instruction::IsEqExact { a, b, .. }
                | Instruction::IsGe { a, b, .. }
                | Instruction::IsLt { a, b, .. } => {
                    if !typed_hot_fixnum_guard_operand(a) || !typed_hot_fixnum_guard_operand(b) {
                        return false;
                    }
                }
                Instruction::GcBif2 { bif, a, b, dst, .. }
                | Instruction::Bif2 { bif, a, b, dst, .. } => {
                    if !matches!(*dst, Register::X(0) | Register::X(1))
                        || !matches!(
                            bif_table.int_fast_op(*bif),
                            Some(IntFastOp::Add | IntFastOp::Sub)
                        )
                        || !typed_hot_arith_operand(a)
                        || !typed_hot_arith_operand(b)
                    {
                        return false;
                    }
                }
                Instruction::Allocate { stack_need, .. } if *stack_need == 1 => {}
                Instruction::Deallocate { n } if *n == 1 => {}
                Instruction::Move { src, dst } => {
                    if !typed_hot_move_admitted(src, *dst) {
                        return false;
                    }
                }
                Instruction::Call { label, arity } => {
                    if *arity != 1 || !member_labels.contains(&label.0) {
                        return false;
                    }
                    let y_len = m
                        .y_depth
                        .get(local_idx)
                        .copied()
                        .or_else(|| m.y_depth.get(local_idx + 1).copied())
                        .unwrap_or(0);
                    if y_len != 1 {
                        return false;
                    }
                    saw_member_call = true;
                }
                Instruction::FuncInfo { .. } => return false,
                _ => return false,
            }
        }
    }

    saw_member_call
}

fn typed_hot_fixnum_guard_operand(op: &Operand) -> bool {
    matches!(
        op,
        Operand::Register(Register::X(0) | Register::X(1))
            | Operand::Register(Register::Y(0))
            | Operand::Literal(_)
    ) && classify_fixnum_operand(op).is_some()
}

fn typed_hot_arith_operand(op: &Operand) -> bool {
    typed_hot_fixnum_guard_operand(op)
}

fn typed_hot_move_admitted(src: &Operand, dst: Register) -> bool {
    match (src, dst) {
        (Operand::Register(Register::X(0) | Register::X(1)), Register::X(0) | Register::X(1)) => {
            true
        }
        (Operand::Register(Register::X(0)), Register::Y(0)) => true,
        (Operand::Literal(t), Register::X(0) | Register::X(1)) => t.as_int().is_some(),
        _ => false,
    }
}

fn compile_fused_non_tail_scc(
    jit_module: &mut JITModule,
    module: &DreamModule,
    members: &[SccMember],
    extern_natives: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<Vec<CompiledFunction>, JitError> {
    if members.len() == 1 {
        return compile_fused_non_tail_direct_scc(
            jit_module,
            module,
            members,
            extern_natives,
            bif_table,
        );
    }

    compile_fused_non_tail_shared_scc(jit_module, module, members, extern_natives, bif_table)
}

fn compile_fused_non_tail_direct_scc(
    jit_module: &mut JITModule,
    module: &DreamModule,
    members: &[SccMember],
    extern_natives: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<Vec<CompiledFunction>, JitError> {
    let mut func_ids = Vec::with_capacity(members.len());
    let mut member_map: HashMap<u32, (FuncId, u32, usize)> = HashMap::new();
    let namespace = JitSymbolNamespace::fresh();
    for (member_index, m) in members.iter().enumerate() {
        let fid = declare_jit_function(
            jit_module,
            namespace,
            &m.func_ir,
            NativeFunctionRole::FusedCall,
            None,
        )?;
        func_ids.push(fid);
        member_map.insert(m.func_ir.entry.0, (fid, m.func_ir.arity, member_index));
    }
    let member_map = Arc::new(member_map);
    let fused_call_labels: Arc<HashSet<u32>> =
        Arc::new(members.iter().map(|m| m.func_ir.entry.0).collect());
    let typed_hot_state = fused_non_tail_typed_hot_admitted(module, members, bif_table);
    let scc_group: Vec<(AtomIndex, u32)> = members
        .iter()
        .map(|m| (m.func_ir.name.clone(), m.func_ir.arity))
        .collect();
    let empty_ext = ExtCallCtx::default();

    let mut states = Vec::with_capacity(members.len());
    for (entry_idx, (m, &fid)) in members.iter().zip(func_ids.iter()).enumerate() {
        let (instrs, source_ips, y_depth) =
            fused_non_tail_entry_body_inputs(module, members, entry_idx);
        let rec = RecursionCtx {
            members: Arc::clone(&member_map),
            base_ip: source_ips.first().copied().unwrap_or(0),
            cache_guarded_x_operands: m.cache_guarded_x_operands,
            tail_return_calls: false,
            fused_tail_labels: Arc::new(HashSet::new()),
            fused_call_labels: Arc::clone(&fused_call_labels),
            fused_entry_labels: Arc::new(Vec::new()),
            typed_hot_state,
        };
        let state = emit_body(
            jit_module,
            module,
            &m.func_ir,
            &instrs,
            &extern_natives.edges,
            &empty_ext,
            Some(rec),
            &y_depth,
            fid,
            bif_table,
            None,
            Some(&source_ips),
            false,
        )?;
        states.push(state);
    }

    finalize_definitions_checked(jit_module)?;

    let mut native_sites = Vec::with_capacity(states.len());
    let specs = states
        .into_iter()
        .map(|state| {
            native_sites.push(Arc::from(state.native_recursion_sites));
            CodeBindingSpec {
                epoch_owner: None,
                slot_owners: Vec::new(),
                materials: state.materials,
                local_contexts: native_context_bindings(extern_natives),
            }
        })
        .collect();
    let bindings = CodeBinding::batch(specs);
    let mut compiled = Vec::with_capacity(members.len());
    for (index, (m, &fid)) in members.iter().zip(func_ids.iter()).enumerate() {
        let code_ptr = jit_module.get_finalized_function(fid);
        maybe_dump_finalized_code(module, &m.func_ir, fid, code_ptr);
        compiled.push(publish_compiled(CompiledFunction {
            code_ptr,
            func_id: fid,
            name: m.func_ir.name.clone(),
            arity: m.func_ir.arity,
            _native_callees: Vec::new(),
            recursive: true,
            process_aware: false,
            scc_group: scc_group.clone(),
            has_ext_calls: false,
            ext_callable: false,
            raw_ext_fixnum: None,
            native_resume_code_ptr: typed_hot_state.then_some(code_ptr),
            native_resume_binding: None,
            native_recursion_sites: Arc::clone(&native_sites[index]),
            code_binding: Arc::clone(&bindings[index]),
            native_target: None,
        }));
    }
    Ok(compiled)
}

fn compile_fused_non_tail_shared_scc(
    jit_module: &mut JITModule,
    module: &DreamModule,
    members: &[SccMember],
    extern_natives: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<Vec<CompiledFunction>, JitError> {
    let namespace = JitSymbolNamespace::fresh();
    let body_fid = declare_jit_function_identity(
        jit_module,
        namespace,
        canonical_fused_body_identity(members),
        None,
    )?;
    let mut entry_func_ids = Vec::with_capacity(members.len());
    let mut member_map: HashMap<u32, (FuncId, u32, usize)> = HashMap::new();
    for (member_index, m) in members.iter().enumerate() {
        let entry_fid = declare_jit_function(
            jit_module,
            namespace,
            &m.func_ir,
            NativeFunctionRole::FusedEntry,
            None,
        )?;
        entry_func_ids.push(entry_fid);
        member_map.insert(m.func_ir.entry.0, (body_fid, m.func_ir.arity, member_index));
    }
    let member_map = Arc::new(member_map);
    let entry_labels: Arc<Vec<u32>> = Arc::new(members.iter().map(|m| m.func_ir.entry.0).collect());
    let fused_call_labels: Arc<HashSet<u32>> = Arc::new(entry_labels.iter().copied().collect());
    let typed_hot_state = fused_non_tail_typed_hot_admitted(module, members, bif_table);
    let scc_group: Vec<(AtomIndex, u32)> = members
        .iter()
        .map(|m| (m.func_ir.name.clone(), m.func_ir.arity))
        .collect();
    let empty_ext = ExtCallCtx::default();
    let (instrs, source_ips, y_depth) = fused_non_tail_shared_body_inputs(module, members);
    let rec = RecursionCtx {
        members: Arc::clone(&member_map),
        base_ip: source_ips.first().copied().unwrap_or(0),
        cache_guarded_x_operands: members[0].cache_guarded_x_operands,
        tail_return_calls: false,
        fused_tail_labels: Arc::new(HashSet::new()),
        fused_call_labels: Arc::clone(&fused_call_labels),
        fused_entry_labels: Arc::clone(&entry_labels),
        typed_hot_state,
    };
    let body_state = emit_body(
        jit_module,
        module,
        &members[0].func_ir,
        &instrs,
        &extern_natives.edges,
        &empty_ext,
        Some(rec),
        &y_depth,
        body_fid,
        bif_table,
        None,
        Some(&source_ips),
        false,
    )?;

    for (m, &entry_fid) in members.iter().zip(entry_func_ids.iter()) {
        emit_entry_label_wrapper(jit_module, entry_fid, body_fid, m.func_ir.entry.0)?;
    }

    finalize_definitions_checked(jit_module)?;

    let body_code_ptr = jit_module.get_finalized_function(body_fid);
    maybe_dump_finalized_code(module, &members[0].func_ir, body_fid, body_code_ptr);

    let shared_native_sites: Arc<[NativeRecursionSite]> =
        Arc::from(body_state.native_recursion_sites.clone());
    let mut specs = vec![CodeBindingSpec {
        epoch_owner: None,
        slot_owners: Vec::new(),
        materials: body_state.materials,
        local_contexts: native_context_bindings(extern_natives),
    }];
    specs.extend((0..members.len()).map(|_| CodeBindingSpec {
        epoch_owner: None,
        slot_owners: Vec::new(),
        materials: MaterializationStore::default(),
        local_contexts: vec![LocalContextBinding::Group(0)],
    }));
    let bindings = CodeBinding::batch(specs);
    let mut compiled = Vec::with_capacity(members.len());
    for (idx, (m, &fid)) in members.iter().zip(entry_func_ids.iter()).enumerate() {
        let code_ptr = jit_module.get_finalized_function(fid);
        maybe_dump_finalized_code(module, &m.func_ir, fid, code_ptr);
        compiled.push(publish_compiled(CompiledFunction {
            code_ptr,
            func_id: fid,
            name: m.func_ir.name.clone(),
            arity: m.func_ir.arity,
            _native_callees: Vec::new(),
            recursive: true,
            process_aware: false,
            scc_group: scc_group.clone(),
            has_ext_calls: false,
            ext_callable: false,
            raw_ext_fixnum: None,
            native_resume_code_ptr: typed_hot_state.then_some(body_code_ptr),
            native_resume_binding: typed_hot_state.then(|| Arc::clone(&bindings[0])),
            native_recursion_sites: if typed_hot_state {
                Arc::clone(&shared_native_sites)
            } else {
                Arc::from(Vec::<NativeRecursionSite>::new())
            },
            code_binding: Arc::clone(&bindings[idx + 1]),
            native_target: None,
        }));
    }
    Ok(compiled)
}

/// Return the order-independent identity of one shared fused SCC body.
///
/// `recursion_scc` intentionally puts the requested head first, so neither the
/// slice head nor traversal order is persistent identity. Admission guarantees
/// a non-empty SCC and unique entry labels; its minimum entry label therefore
/// identifies the same member set for every requested head and permutation.
fn canonical_fused_body_identity(members: &[SccMember]) -> NativeFunctionIdentity {
    let entry_label = members
        .iter()
        .map(|member| member.func_ir.entry.0)
        .min()
        .expect("shared fused SCC admission guarantees at least one member");
    NativeFunctionIdentity::new(entry_label, NativeFunctionRole::FusedBody)
}

fn fused_non_tail_entry_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    for idx in 0..members.len() {
        if idx != entry_idx {
            order.push(idx);
        }
    }

    let total_len: usize = order
        .iter()
        .map(|&idx| {
            let (s, e) = function_instruction_range(module, &members[idx].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for idx in order {
        let member = &members[idx];
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

fn fused_non_tail_shared_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let total_len: usize = members
        .iter()
        .map(|m| {
            let (s, e) = function_instruction_range(module, &m.func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for member in members {
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn static_fused_native_resume_sites(
    module: &DreamModule,
    root_entry: u32,
    retained_entries: &[u32],
    bif_table: &BifTable,
) -> Option<Arc<[NativeRecursionSite]>> {
    let root = module
        .functions
        .iter()
        .find(|function| function.entry.0 == root_entry)?;
    let mut members = recursion_scc(module, root, bif_table)?;
    members.sort_by_key(|member| member.func_ir.entry.0);

    let mut expected = retained_entries.to_vec();
    expected.sort_unstable();
    expected.dedup();
    let actual: Vec<_> = members
        .iter()
        .map(|member| member.func_ir.entry.0)
        .collect();
    if members.len() <= 1
        || actual != expected
        || !fused_non_tail_scc_admitted(module, &members)
        || !fused_non_tail_typed_hot_admitted(module, &members, bif_table)
    {
        return None;
    }

    let member_labels: HashSet<_> = actual.into_iter().collect();
    let (instructions, source_ips, y_depth) = fused_non_tail_shared_body_inputs(module, &members);
    let sites = instructions
        .iter()
        .enumerate()
        .filter_map(|(index, instruction)| {
            let Instruction::Call { label, .. } = instruction else {
                return None;
            };
            member_labels.contains(&label.0).then(|| {
                let resume_ip = source_ips
                    .get(index + 1)
                    .copied()
                    .unwrap_or_else(|| source_ips[index] + 1);
                let y_len = y_depth
                    .get(index + 1)
                    .copied()
                    .unwrap_or_else(|| y_depth.get(index).copied().unwrap_or(0));
                NativeRecursionSite {
                    id: 0,
                    resume_ip,
                    y_len,
                }
            })
        })
        .enumerate()
        .map(|(index, mut site)| {
            site.id = index + 1;
            site
        })
        .collect::<Vec<_>>();
    (!sites.is_empty()).then(|| Arc::from(sites))
}

fn compile_fused_tail_scc(
    jit_module: &mut JITModule,
    module: &DreamModule,
    members: &[SccMember],
    extern_natives: &JitNativeCalleePlan,
    bif_table: &BifTable,
) -> Result<Vec<CompiledFunction>, JitError> {
    let mut func_ids = Vec::with_capacity(members.len());
    let mut member_map: HashMap<u32, (FuncId, u32, usize)> = HashMap::new();
    let namespace = JitSymbolNamespace::fresh();
    for (member_index, m) in members.iter().enumerate() {
        let fid = declare_jit_function(
            jit_module,
            namespace,
            &m.func_ir,
            NativeFunctionRole::FusedTail,
            None,
        )?;
        func_ids.push(fid);
        member_map.insert(m.func_ir.entry.0, (fid, m.func_ir.arity, member_index));
    }
    let member_map = Arc::new(member_map);
    let fused_tail_labels: Arc<HashSet<u32>> =
        Arc::new(members.iter().map(|m| m.func_ir.entry.0).collect());
    let scc_group: Vec<(AtomIndex, u32)> = members
        .iter()
        .map(|m| (m.func_ir.name.clone(), m.func_ir.arity))
        .collect();
    let empty_ext = ExtCallCtx::default();

    let mut states = Vec::with_capacity(members.len());
    for (entry_idx, (m, &fid)) in members.iter().zip(func_ids.iter()).enumerate() {
        let (instrs, source_ips, y_depth) = fused_tail_body_inputs(module, members, entry_idx);
        let rec = RecursionCtx {
            members: Arc::clone(&member_map),
            base_ip: source_ips.first().copied().unwrap_or(0),
            cache_guarded_x_operands: m.cache_guarded_x_operands,
            tail_return_calls: false,
            fused_tail_labels: Arc::clone(&fused_tail_labels),
            fused_call_labels: Arc::new(HashSet::new()),
            fused_entry_labels: Arc::new(Vec::new()),
            typed_hot_state: false,
        };
        let state = emit_body(
            jit_module,
            module,
            &m.func_ir,
            &instrs,
            &extern_natives.edges,
            &empty_ext,
            Some(rec),
            &y_depth,
            fid,
            bif_table,
            None,
            Some(&source_ips),
            false,
        )?;
        states.push(state);
    }

    finalize_definitions_checked(jit_module)?;

    let specs = states
        .into_iter()
        .map(|state| CodeBindingSpec {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials: state.materials,
            local_contexts: native_context_bindings(extern_natives),
        })
        .collect();
    let bindings = CodeBinding::batch(specs);
    let mut compiled = Vec::with_capacity(members.len());
    for (index, (m, &fid)) in members.iter().zip(func_ids.iter()).enumerate() {
        let code_ptr = jit_module.get_finalized_function(fid);
        maybe_dump_finalized_code(module, &m.func_ir, fid, code_ptr);
        compiled.push(publish_compiled(CompiledFunction {
            code_ptr,
            func_id: fid,
            name: m.func_ir.name.clone(),
            arity: m.func_ir.arity,
            _native_callees: Vec::new(),
            recursive: true,
            process_aware: false,
            scc_group: scc_group.clone(),
            has_ext_calls: false,
            ext_callable: false,
            raw_ext_fixnum: None,
            native_resume_code_ptr: None,
            native_resume_binding: None,
            native_recursion_sites: Arc::from(Vec::<NativeRecursionSite>::new()),
            code_binding: Arc::clone(&bindings[index]),
            native_target: None,
        }));
    }
    Ok(compiled)
}

fn fused_tail_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    order.extend((0..members.len()).filter(|&i| i != entry_idx));

    let total_len = order
        .iter()
        .map(|&i| {
            let (s, e) = function_instruction_range(module, &members[i].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for i in order {
        let (s, e) = function_instruction_range(module, &members[i].func_ir);
        instrs.extend(module.instructions[s..e].iter().cloned());
        source_ips.extend(s..e);
        y_depth.extend_from_slice(&members[i].y_depth);
    }

    debug_assert_eq!(instrs.len(), source_ips.len());
    debug_assert_eq!(instrs.len(), y_depth.len());
    (instrs, source_ips, y_depth)
}

/// Emit one region instance's instructions into the current Cranelift block.
///
/// Re-entrant: at a local `Call` to an inlinable callee it recurses on the
/// callee's slice (S3a inter-function inlining), so a hot head and its callees
/// compile into ONE native region entered once from the seam. `cont` is the
/// caller's post-call continuation block for an inlined body (a callee `Return`
/// jumps there); `None` marks the head (a `Return` returns from the region).
/// `inst_id` namespaces this instance's label blocks; `next_inst_id` hands each
/// splice a fresh id. See
/// `docs/perf/experiments/jit-s3-inter-function-inlining.md`.
// `bif_table` is threaded to the `GcBif2`/`Bif2` arms so the Tier-2 fixnum
// fast-path can classify a BIF via `BifTable::int_fast_op` at compile time; the
// consumer lands with the fast-path codegen (see `docs/perf/experiments/jit-tier2.md`).
#[allow(clippy::only_used_in_recursion)]
#[allow(clippy::too_many_lines)]
fn emit_instrs(
    builder: &mut FunctionBuilder<'_>,
    state: &mut State,
    helper_abi: &HelperCallAbi,
    jit_module: &mut impl Module,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    instrs: &[Instruction],
    source_ips: Option<&[usize]>,
    cont: Option<Block>,
    inst_id: u32,
    next_inst_id: &mut u32,
    bif_scratch_count: &mut usize,
    self_loop: SelfLoop,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    bif_table: &BifTable,
    // #207 EXACT: when true, emit a per-block `frame.fcalls` decrement for each
    // instruction's `StandardCost` (CFG-aware reduction accounting). Off for S3b
    // self-tail loop bodies + recursion-mode regions (they charge via their
    // backedge / burst driver); inherited into inlined callees. See `emit_body`.
    charge: bool,
    process_mode: bool,
    inline_unwind: &[InlineUnwindFrame],
) -> Result<(), JitError> {
    // Recursion-mode unwind blocks to fill after the main emission: each spills
    // the live activation frame (`shim_spill_frame` with a compile-time
    // `resume_ip` + `len`) and returns `JITFRAME_UNWIND`. Collected here (rather
    // than filled inline) so the emitter never has to switch away from the block
    // it is building. Empty (and unused) outside recursion mode.
    let mut unwind_blocks: Vec<PendingUnwindBlock> = Vec::new();
    let mut native_yield_blocks: Vec<PendingNativeYieldBlock> = Vec::new();
    let mut process_exit_blocks: Vec<PendingProcessExitBlock> = Vec::new();
    let typed_hot_state = rec.as_ref().is_some_and(|r| r.typed_hot_state);
    let typed_bail_block = typed_hot_state.then(|| builder.create_block());
    let typed_initial_fcalls = typed_hot_state.then(|| {
        builder
            .ins()
            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
    });
    let typed_initial_cont_len = typed_hot_state.then(|| {
        builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET)
    });

    // Create this instance's label-target blocks up front so forward branches
    // (fail labels, select dispatch) resolve. Namespaced by `inst_id` so a
    // callee spliced more than once gets disjoint blocks per splice.
    for instr in instrs {
        if let Instruction::Label { n } = instr {
            state
                .label_blocks
                .entry((inst_id, *n))
                .or_insert_with(|| builder.create_block());
        }
    }
    // S3b: the head's own entry-label block is the self-tail loop header. It must
    // NOT be sealed on first encounter (the Label handler below) because the
    // backedge adds a second predecessor later; `seal_all_blocks` seals it once the
    // whole region is emitted. Only the head instance (inst_id 0) can loop. Fused
    // tail-cycle member labels use the same delayed seal because member jumps can
    // add predecessors after the target label's textual block was emitted.
    let loop_header_key = (inst_id == 0).then_some((0u32, self_loop.label));
    let loop_lattice_on =
        inst_id == 0 && rec.is_none() && lattice_eligible(instrs, self_loop, bif_table, ext);
    let fused_tail_label_arity = rec.as_ref().and_then(|r| {
        if r.fused_tail_labels.is_empty() {
            None
        } else {
            r.members
                .values()
                .next()
                .map(|(_, arity, _)| *arity as usize)
        }
    });
    let raw_tail_budget_state = !typed_hot_state && fused_tail_label_arity.is_some();
    let raw_tail_initial_fcalls = raw_tail_budget_state.then(|| {
        builder
            .ins()
            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
    });
    let raw_lattice_label_arity = loop_lattice_on
        .then_some(self_loop.arity as usize)
        .or(fused_tail_label_arity);
    let raw_lattice_labels = if loop_lattice_on || fused_tail_label_arity.is_some() {
        raw_lattice_branch_param_labels(instrs, &state.label_blocks, inst_id)
    } else {
        HashSet::new()
    };
    let mut typed_label_y_lens: HashMap<u32, usize> = HashMap::new();
    if typed_hot_state {
        for (idx, instr) in instrs.iter().enumerate() {
            let Instruction::Label { n } = instr else {
                continue;
            };
            let y_len = y_depth.get(idx).copied().unwrap_or(0);
            typed_label_y_lens.insert(*n, y_len);
            let block = state.label_blocks[&(inst_id, *n)];
            builder.append_block_param(block, I64);
            if y_len > 0 {
                builder.append_block_param(block, I64);
            }
            builder.append_block_param(block, I32);
            builder.append_block_param(block, I64);
        }
    }
    for &label in &raw_lattice_labels {
        if loop_header_key == Some((inst_id, label)) {
            continue;
        }
        if rec
            .as_ref()
            .is_some_and(|r| r.fused_tail_labels.contains(&label))
        {
            continue;
        }
        let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
            continue;
        };
        let arity = raw_lattice_label_arity.expect("raw lattice labels require an arity");
        for _ in 0..arity {
            builder.append_block_param(block, I64);
        }
        if raw_tail_budget_state {
            builder.append_block_param(block, I32);
        }
    }
    let mut continuation_sites: HashMap<usize, ContinuationSite> = HashMap::new();
    let mut continuation_dispatch: Vec<ContinuationSite> = Vec::new();
    if let Some(rec) = rec.as_ref()
        && !rec.fused_call_labels.is_empty()
    {
        for (idx, instr) in instrs.iter().enumerate() {
            let Instruction::Call { label, .. } = instr else {
                continue;
            };
            if !rec.fused_call_labels.contains(&label.0) {
                continue;
            }
            let site = ContinuationSite {
                id: (continuation_dispatch.len() + 1) as i64,
                block: builder.create_block(),
                resume_ip: rec_source_ip_after(rec, idx, source_ips) as i64,
                y_len: y_depth
                    .get(idx + 1)
                    .copied()
                    .unwrap_or_else(|| y_depth.get(idx).copied().unwrap_or(0))
                    as i64,
            };
            if typed_hot_state {
                builder.append_block_param(site.block, I64);
                builder.append_block_param(site.block, I64);
                builder.append_block_param(site.block, I32);
                builder.append_block_param(site.block, I64);
            }
            continuation_sites.insert(idx, site);
            continuation_dispatch.push(site);
        }
    }
    if typed_hot_state {
        state.native_recursion_sites = continuation_dispatch
            .iter()
            .map(|site| NativeRecursionSite {
                id: site.id as usize,
                resume_ip: site.resume_ip as usize,
                y_len: site.y_len as usize,
            })
            .collect();
    }
    let fused_return_block = rec
        .as_ref()
        .is_some_and(|r| !r.fused_call_labels.is_empty())
        .then(|| {
            let block = builder.create_block();
            if typed_hot_state {
                builder.append_block_param(block, I64);
                builder.append_block_param(block, I32);
                builder.append_block_param(block, I64);
            }
            block
        });
    if let Some(rec) = rec.as_ref()
        && !rec.fused_tail_labels.is_empty()
    {
        for (&label, &(_, arity, _)) in rec.members.iter() {
            if !rec.fused_tail_labels.contains(&label) {
                continue;
            }
            let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
                continue;
            };
            for _ in 0..arity {
                builder.append_block_param(block, I64);
            }
            if raw_tail_budget_state {
                builder.append_block_param(block, I32);
            }
        }
    }
    if let Some(rec) = rec.as_ref()
        && typed_hot_state
    {
        for (&label, &(_, arity, _)) in rec.members.iter() {
            if !rec.fused_call_labels.contains(&label) {
                continue;
            }
            let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
                continue;
            };
            if typed_label_y_lens.contains_key(&label) {
                continue;
            }
            for _ in 0..arity {
                builder.append_block_param(block, I64);
            }
        }
    }

    // `block_terminated`: true when the current block has a terminator
    // (return, jump, brif). New instructions should not be added.
    let fused_entry_dispatched = if let Some(rec) = rec.as_ref()
        && inst_id == 0
        && !rec.fused_entry_labels.is_empty()
    {
        emit_fused_entry_dispatch(
            builder,
            frame_ptr,
            &rec.fused_entry_labels,
            &state.label_blocks,
            inst_id,
            if typed_hot_state {
                Some(1)
            } else {
                fused_tail_label_arity
            },
            if typed_hot_state {
                typed_initial_fcalls
            } else {
                raw_tail_initial_fcalls
            },
            typed_initial_cont_len,
            if typed_hot_state {
                typed_bail_block
            } else if raw_tail_budget_state {
                Some(deopt_block)
            } else {
                None
            },
        );
        true
    } else {
        false
    };
    let mut block_terminated = fused_entry_dispatched;

    // Tier-2 cross-op unboxed lattice: carries raw i64 accumulator values
    // across the S3b self-tail-loop backedge, across a straight-line leaf
    // arithmetic chain, or across straight-line segments inside recursion-mode
    // bodies. The self-tail mode establishes PHI params at the loop header; the
    // leaf and recursion-segment modes start empty and lazily record fast-path
    // results, flushing before calls or any slab-observing shim.
    let mut lattice = UnboxedLattice::default();
    let leaf_lattice_on =
        rec.is_none() && !loop_lattice_on && leaf_lattice_eligible(instrs, bif_table);
    let recursion_lattice_on =
        rec.is_some() && !loop_lattice_on && segment_lattice_eligible(instrs, bif_table);
    if leaf_lattice_on || recursion_lattice_on {
        lattice.active = true;
        lattice.cache_guarded_x_operands = rec
            .as_ref()
            .map(|r| r.cache_guarded_x_operands)
            .unwrap_or(false);
        LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let inline_immediate_y_frame = loop_lattice_on
        || rec
            .as_ref()
            .is_some_and(|r| !r.fused_call_labels.is_empty());
    let mut typed_budget = HotBudget::new(typed_initial_fcalls);
    let mut raw_tail_budget = HotBudget::new(raw_tail_initial_fcalls);
    let mut typed_cont_len = typed_initial_cont_len;
    // True iff `typed_cont_len` currently holds a length that was just POPPED off
    // the continuation stack (a resume site block's carried length), so the top
    // slot it addresses was already validated by the pop. A fused push using that
    // length is a sibling-call re-descend and can skip its capacity check
    // (`emit_typed_cont_push`). Reset to false whenever `typed_cont_len` is set to
    // a GROWTH length (initial / loop-head), set true on a resume-block entry.
    let mut typed_cont_len_popped = false;
    let mut skip_until = 0usize;

    for (idx, instr) in instrs.iter().enumerate() {
        if idx < skip_until {
            continue;
        }
        // Recursion mode: shadow the shared `deopt_block` with a per-instruction
        // cold UNWIND block. Any arm that would branch to `deopt_block` (a fixnum
        // guard miss, an unguarded BIF raise, a data-access shape mismatch, a
        // slab-full `allocate`, a select fall-to-deopt) instead spills THIS
        // activation's live Y frame at `resume_ip = base_ip + idx` (the faulting
        // op, which has not observably executed) and returns `JITFRAME_UNWIND`.
        // The block is filled after the main emission (see `unwind_blocks`); a
        // block no arm branches to is dead and DCE'd. Leaf mode keeps the shared
        // block (deopt re-run) untouched.
        let deopt_block = if let Some(rec) = rec.as_ref() {
            if let Some(tb) = typed_bail_block {
                tb
            } else {
                let ub = builder.create_block();
                let resume_ip = rec_source_ip(rec, idx, source_ips) as i64;
                let len = y_depth.get(idx).copied().unwrap_or(0) as i64;
                unwind_blocks.push(PendingUnwindBlock {
                    block: ub,
                    resume_ip,
                    y_len: len,
                    replay_cost: StandardCost::cost(instr) as i32,
                    materialization: UnwindMaterialization::Boxed,
                });
                ub
            }
        } else if process_mode {
            process_exit_block(builder, &mut process_exit_blocks, source_ips, y_depth, idx)
        } else {
            deopt_block
        };

        if let Some(window) =
            static_append_nil_rhs_frame_window(instrs, idx, self_loop.label, self_loop.arity)
        {
            if block_terminated {
                continue;
            }
            let src_x = window.append_src_x;
            flush_lattice_x(
                builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice, src_x,
            );
            if charge {
                let cost = instrs[idx..window.end]
                    .iter()
                    .map(StandardCost::cost)
                    .sum::<u32>() as i32;
                if typed_hot_state {
                    typed_budget.charge(cost);
                } else if raw_tail_budget_state {
                    raw_tail_budget.charge(cost);
                } else {
                    charge_reductions(builder, frame_ptr, cost);
                }
            }
            STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let src_v = builder.ins().iconst(I64, src_x as i64);
            let ret = call_helper!(
                builder,
                helper_abi,
                NativeHelper::AppendNilRhsCachedX,
                frame_ptr,
                ctx_ptr,
                src_v,
                zero,
                zero
            );
            let cont_block = builder.create_block();
            builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
            skip_until = window.end;
            block_terminated = false;
            continue;
        }

        if let Some(window) = static_append_nil_rhs_window(instrs, idx) {
            if block_terminated {
                continue;
            }
            let src_x = window.src_x;
            flush_lattice_x(
                builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice, src_x,
            );
            if charge {
                let cost = instrs[idx..idx + 4]
                    .iter()
                    .map(StandardCost::cost)
                    .sum::<u32>() as i32;
                if typed_hot_state {
                    typed_budget.charge(cost);
                } else if raw_tail_budget_state {
                    raw_tail_budget.charge(cost);
                } else {
                    charge_reductions(builder, frame_ptr, cost);
                }
            }
            STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let src_v = builder.ins().iconst(I64, src_x as i64);
            let append_shim = if window.cacheable {
                NativeHelper::AppendNilRhsCachedX
            } else {
                NativeHelper::AppendNilRhsX
            };
            let ret = call_helper!(
                builder,
                helper_abi,
                append_shim,
                frame_ptr,
                ctx_ptr,
                src_v,
                zero,
                zero
            );
            let cont_block = builder.create_block();
            builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
            skip_until = idx + 4;
            block_terminated = false;
            continue;
        }

        // Tier-2 lattice coherence: any instruction that reads or writes the X
        // slab through a shim (NOT through the fixnum fast path / Move lattice
        // propagation) needs the lattice flushed first, because a lattice-held
        // register has a STALE boxed occupant. The fixnum-arith / fixnum-cmp /
        // exact-fixnum-compare / Move arms manage their own lattice
        // interaction; the catch-all below covers every other instruction
        // (Return, data access, Bif1, etc.). Line / TestHeap / Label /
        // Allocate / Deallocate / CallOnly are excluded (no-ops, control flow,
        // or handled by their own arm).
        let typed_keeps_raw_state = typed_hot_state
            && matches!(
                instr,
                Instruction::Call { .. } | Instruction::Return | Instruction::IsInteger { .. }
            );
        let raw_ext_keeps_lattice = raw_ext_fixnum_for_instr(ext, instr).is_some();
        if lattice.active
            && !typed_keeps_raw_state
            && !raw_ext_keeps_lattice
            && !matches!(
                instr,
                Instruction::GcBif2 { .. }
                    | Instruction::Bif2 { .. }
                    | Instruction::IsEqExact { .. }
                    | Instruction::IsGe { .. }
                    | Instruction::IsLt { .. }
                    | Instruction::IsInteger { .. }
                    | Instruction::SelectVal { .. }
                    | Instruction::Move { .. }
                    | Instruction::Swap { .. }
                    | Instruction::Line { .. }
                    | Instruction::TestHeap { .. }
                    | Instruction::Label { .. }
                    | Instruction::Allocate { .. }
                    | Instruction::AllocateHeap { .. }
                    | Instruction::Deallocate { .. }
                    | Instruction::CallOnly { .. }
            )
        {
            flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
        }
        // #207 EXACT (CFG-aware): charge this instruction's `StandardCost` into the
        // block that will execute it, matching the interpreter's per-dispatch
        // charge on the taken path. A `Label` first switches to its OWN block, so
        // its charge is emitted inside the `Label` arm (into the label block, where
        // control lands); every OTHER instruction charges here, into the current
        // block, before its code -- and before any branch it emits, because the
        // interpreter charges the instruction whether or not its guard/branch is
        // taken. A whole-region deopt discards `frame.fcalls`; a recursion unwind
        // that resumes at this instruction refunds its charge in the
        // per-instruction unwind block. Skipped for dead code after a terminator
        // (`block_terminated`) and when `charge` is off. The decrement is a no-op
        // for a zero-cost guard/comparison op.
        if charge && !block_terminated && !matches!(instr, Instruction::Label { .. }) {
            let cost = StandardCost::cost(instr) as i32;
            if typed_hot_state {
                typed_budget.charge(cost);
            } else if raw_tail_budget_state {
                raw_tail_budget.charge(cost);
            } else {
                charge_reductions(builder, frame_ptr, cost);
            }
        }
        match instr {
            // No-ops. (`Trim` is NOT here: it renumbers Y registers in the
            // interpreter, which no shim models -- `unsupported_name` rejects
            // any trimming region, so it can never reach the emitter.)
            Instruction::Line { .. } => {}

            Instruction::TestHeap { heap_need, .. } => {
                if block_terminated {
                    continue;
                }
                let failure = if rec.is_some() || process_mode {
                    HeapNeedFailure::Existing(deopt_block)
                } else {
                    HeapNeedFailure::LeafResume {
                        resume_ip: process_source_ip(source_ips, idx),
                        y_len: process_y_len(y_depth, idx),
                    }
                };
                emit_heap_need_check(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    *heap_need,
                    false,
                    failure,
                    &lattice,
                    inline_unwind,
                );
                block_terminated = false;
            }

            Instruction::Label { n } => {
                let new_block = state.label_blocks[&(inst_id, *n)];
                let is_loop_header = loop_header_key == Some((inst_id, *n));
                let is_fused_tail_target = rec
                    .as_ref()
                    .is_some_and(|r| r.fused_tail_labels.contains(n));
                let is_fused_tail_body = rec
                    .as_ref()
                    .is_some_and(|r| !r.fused_tail_labels.is_empty());
                let is_fused_call_target = rec
                    .as_ref()
                    .is_some_and(|r| r.fused_call_labels.contains(n));
                let is_fused_call_body = rec
                    .as_ref()
                    .is_some_and(|r| !r.fused_call_labels.is_empty());
                let delay_seal = is_loop_header
                    || is_fused_tail_target
                    || is_fused_tail_body
                    || is_fused_call_target
                    || is_fused_call_body;
                let fused_tail_arity = rec.as_ref().and_then(|r| {
                    is_fused_tail_target
                        .then(|| r.members.get(n).map(|(_, arity, _)| *arity as usize))
                        .flatten()
                });
                let typed_label_y_len = typed_label_y_lens.get(n).copied();
                let raw_label_arity = if typed_hot_state {
                    None
                } else if is_loop_header && loop_lattice_on {
                    Some(self_loop.arity as usize)
                } else if raw_lattice_labels.contains(n) {
                    raw_lattice_label_arity
                } else {
                    fused_tail_arity
                };
                if !block_terminated {
                    if let Some(y_len) = typed_label_y_len {
                        let mut args = Vec::with_capacity(3 + usize::from(y_len > 0));
                        args.push(BlockArg::from(typed_hot_x0_value(
                            builder,
                            frame_ptr,
                            deopt_block,
                            &lattice,
                        )));
                        if y_len > 0 {
                            args.push(BlockArg::from(typed_hot_y0_value(&lattice)));
                        }
                        args.push(BlockArg::from(typed_budget.value(builder)));
                        args.push(BlockArg::from(typed_hot_cont_len_value(typed_cont_len)));
                        builder.ins().jump(new_block, &args);
                    } else if let Some(arity) = raw_label_arity {
                        if is_loop_header && loop_lattice_on {
                            // Loop-header PHI: one i64 block param per
                            // accumulator. The entry edge guards each
                            // accumulator is fixnum; the backedge edge supplies
                            // the raw value from the lattice.
                            for _ in 0..arity {
                                builder.append_block_param(new_block, I64);
                            }
                            let mut entry_vals = Vec::with_capacity(arity);
                            for i in 0..arity {
                                entry_vals.push(emit_guarded_x_fixnum_value(
                                    builder,
                                    frame_ptr,
                                    deopt_block,
                                    i,
                                ));
                            }
                            let entry_args: Vec<BlockArg> =
                                entry_vals.into_iter().map(BlockArg::from).collect();
                            builder.ins().jump(new_block, &entry_args);
                        } else {
                            let mut args = raw_lattice_x_branch_args(
                                builder,
                                frame_ptr,
                                deopt_block,
                                arity,
                                &lattice,
                            );
                            if raw_tail_budget_state {
                                args.push(BlockArg::from(raw_tail_budget.value(builder)));
                            }
                            builder.ins().jump(new_block, &args);
                        }
                    } else {
                        builder.ins().jump(new_block, &[]);
                    }
                }
                builder.switch_to_block(new_block);
                // Defer sealing the self-tail loop header (the backedge adds a
                // second predecessor later) and fused tail-cycle labels;
                // `seal_all_blocks` seals them at the end.
                if !delay_seal {
                    builder.seal_block(new_block);
                }
                if let Some(y_len) = typed_label_y_len {
                    let params = builder.block_params(new_block);
                    typed_budget.set(Some(params[1 + usize::from(y_len > 0)]));
                    typed_cont_len = Some(params[2 + usize::from(y_len > 0)]);
                    // A label / loop-head carries a GROWTH length (the descend
                    // jump threads the just-pushed length here), not a popped one.
                    typed_cont_len_popped = false;
                }
                // #207 EXACT: charge the label's own dispatch cost into ITS block
                // (control has just landed here), so a label reached on only one arm
                // is charged only on that arm and a merge label is charged once per
                // run -- exactly as the interpreter charges the label when it reaches
                // it. Unconditional: a reached label always executes (a dead label
                // block is DCE'd along with its charge). Off in S3b / recursion.
                if charge {
                    let cost = StandardCost::cost(instr) as i32;
                    if typed_hot_state {
                        typed_budget.charge(cost);
                    } else if raw_tail_budget_state {
                        raw_tail_budget.charge(cost);
                    } else {
                        charge_reductions(builder, frame_ptr, cost);
                    }
                }
                block_terminated = false;
                // Populate the lattice from the PHI params (the raw SSA values
                // for x[0..arity] at the loop header). Subsequent fixnum-arith
                // ops read these directly, eliding load + guard + extract.
                if let Some(y_len) = typed_label_y_len {
                    lattice.active = true;
                    LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    clear_lattice_values(&mut lattice);
                    let params = builder.block_params(new_block);
                    set_lattice_x(&mut lattice, 0, params[0]);
                    if y_len > 0 {
                        set_lattice_y(&mut lattice, 0, params[1]);
                    }
                } else if let Some(arity) = raw_label_arity {
                    lattice.active = true;
                    LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    clear_lattice_values(&mut lattice);
                    let params = builder.block_params(new_block);
                    for (i, &param) in params.iter().take(arity).enumerate() {
                        set_lattice_x(&mut lattice, i, param);
                    }
                    if raw_tail_budget_state {
                        raw_tail_budget.set(Some(params[arity]));
                    }
                }
            }

            Instruction::FuncInfo { .. } => {
                // Reaching FuncInfo at runtime = no clause matched. Leaf mode
                // returns DEOPT (re-run raises function_clause); recursion mode
                // UNWINDS at this ip (the reconstructed interp run raises the
                // function_clause with the faithful recursive stacktrace). A
                // FuncInfo never actually appears in a head slice (the slice ends
                // before the next prologue), so this is defensive either way.
                if !block_terminated {
                    if rec.is_some() || process_mode {
                        builder.ins().jump(deopt_block, &[]);
                    } else {
                        let v = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
                        builder.ins().return_(&[v]);
                    }
                    block_terminated = true;
                }
            }

            Instruction::Return => {
                if !block_terminated {
                    if let Some(return_block) = fused_return_block {
                        if typed_hot_state {
                            let raw = lattice.vals.get(&0).copied().unwrap_or_else(|| {
                                emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0)
                            });
                            let fcalls = typed_budget.value(builder);
                            let cont_len = typed_hot_cont_len_value(typed_cont_len);
                            builder.ins().jump(
                                return_block,
                                &[
                                    BlockArg::from(raw),
                                    BlockArg::from(fcalls),
                                    BlockArg::from(cont_len),
                                ],
                            );
                            clear_lattice_values(&mut lattice);
                        } else {
                            builder.ins().jump(return_block, &[]);
                        }
                    } else {
                        match cont {
                            // Head region: a real return from the whole native body.
                            None => {
                                if raw_tail_budget_state {
                                    let fcalls = raw_tail_budget.value(builder);
                                    emit_store_fcalls(builder, frame_ptr, fcalls);
                                }
                                let v = builder.ins().iconst(I64, JITFRAME_OK as i64);
                                builder.ins().return_(&[v]);
                            }
                            // Inlined callee (S3a): jump to the caller's post-call
                            // continuation block instead of returning natively.
                            Some(cont_block) => {
                                builder.ins().jump(cont_block, &[]);
                            }
                        }
                    }
                    block_terminated = true;
                }
            }

            Instruction::Move { src, dst } => {
                if block_terminated {
                    continue;
                }
                if typed_hot_state
                    && let (Operand::Register(Register::X(src_x)), Register::Y(0)) = (src, *dst)
                {
                    let raw = lattice
                        .vals
                        .get(&(*src_x as usize))
                        .copied()
                        .unwrap_or_else(|| {
                            emit_guarded_x_fixnum_value(
                                builder,
                                frame_ptr,
                                deopt_block,
                                *src_x as usize,
                            )
                        });
                    let lower = lattice.x_lower_bounds.get(&(*src_x as usize)).copied();
                    set_lattice_y_with_lower(&mut lattice, 0, raw, lower);
                    block_terminated = false;
                    continue;
                }
                if inline_immediate_y_frame
                    && let (Operand::Register(Register::X(src_x)), Register::Y(dst_y)) = (src, *dst)
                {
                    let raw = lattice.vals.get(&(*src_x as usize)).copied();
                    let lower = lattice.x_lower_bounds.get(&(*src_x as usize)).copied();
                    emit_inline_move_x_y_immediate(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        *src_x as usize,
                        dst_y as usize,
                        &lattice,
                    );
                    if let Some(raw) = raw {
                        set_lattice_y_with_lower(&mut lattice, dst_y as usize, raw, lower);
                    } else {
                        remove_lattice_y(&mut lattice, dst_y as usize);
                    }
                    block_terminated = false;
                    continue;
                }
                // Lattice propagation: when the lattice is active, a Move
                // `X(s) -> X(d)` where s has a known raw SSA value, or a
                // fixnum literal -> X(d), elides the slab write (the boxed
                // value is written lazily at the backedge flush or a non-
                // lattice read). The raw SSA value is carried in the lattice so
                // the next fixnum-arith op reads it directly.
                if lattice.active {
                    if let Register::X(d) = *dst {
                        let d = d as usize;
                        let propagated = match src {
                            Operand::Register(Register::X(s)) => {
                                let s = *s as usize;
                                lattice.vals.get(&s).copied().map(|v| {
                                    let lower = lattice.x_lower_bounds.get(&s).copied();
                                    set_lattice_x_with_lower(&mut lattice, d, v, lower);
                                })
                            }
                            Operand::Register(Register::Y(s)) => {
                                let s = *s as usize;
                                lattice.y_vals.get(&s).copied().map(|v| {
                                    let lower = lattice.y_lower_bounds.get(&s).copied();
                                    set_lattice_x_with_lower(&mut lattice, d, v, lower);
                                })
                            }
                            Operand::Literal(t) => t.as_int().map(|n| {
                                let v = builder.ins().iconst(I64, n);
                                set_lattice_x_with_lower(&mut lattice, d, v, Some(n));
                            }),
                        };
                        if propagated.is_some() {
                            block_terminated = false;
                            continue;
                        }
                        // Not propagatable: flush, then emit the real Move so
                        // the slab is coherent for the shim.
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                        emit_move(
                            builder, state, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                        );
                        block_terminated = false;
                        continue;
                    }
                    if let Register::Y(d) = *dst {
                        let d = d as usize;
                        if let Operand::Register(Register::X(s)) = src
                            && let Some(&raw) = lattice.vals.get(&(*s as usize))
                        {
                            let lower = lattice.x_lower_bounds.get(&(*s as usize)).copied();
                            emit_inline_move_x_y_immediate(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                *s as usize,
                                d,
                                &lattice,
                            );
                            set_lattice_y_with_lower(&mut lattice, d, raw, lower);
                            block_terminated = false;
                            continue;
                        }
                        if let Operand::Register(Register::Y(s)) = src
                            && let Some(&raw) = lattice.y_vals.get(&(*s as usize))
                        {
                            let lower = lattice.y_lower_bounds.get(&(*s as usize)).copied();
                            set_lattice_y_with_lower(&mut lattice, d, raw, lower);
                            block_terminated = false;
                            continue;
                        }
                        if let Operand::Literal(t) = src
                            && let Some(n) = t.as_int()
                        {
                            let raw = builder.ins().iconst(I64, n);
                            set_lattice_y_with_lower(&mut lattice, d, raw, Some(n));
                            emit_move(
                                builder, state, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                            );
                            block_terminated = false;
                            continue;
                        }
                    }
                    // dst is Y with a non-raw source: only an X source is read
                    // from the X slab, and only that source slot must be
                    // coherent. Do not flush unrelated raw X facts.
                    if let Operand::Register(Register::X(s)) = src {
                        flush_lattice_x(
                            builder,
                            helper_abi,
                            frame_ptr,
                            ctx_ptr,
                            zero,
                            &lattice,
                            *s as usize,
                        );
                    }
                }
                emit_move(
                    builder, state, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                );
            }

            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                if block_terminated {
                    continue;
                }
                let heap_need = match instr {
                    Instruction::Allocate { .. } => 0,
                    Instruction::AllocateHeap { heap_need, .. } => *heap_need,
                    _ => unreachable!(),
                };
                let combined_need = heap_need
                    .saturating_add(u32::from(*stack_need))
                    .saturating_add(1);
                let failure = if rec.is_some() || process_mode {
                    HeapNeedFailure::Existing(deopt_block)
                } else {
                    HeapNeedFailure::LeafResume {
                        resume_ip: process_source_ip(source_ips, idx),
                        y_len: process_y_len(y_depth, idx),
                    }
                };
                emit_heap_need_check(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    combined_need,
                    typed_hot_state && heap_need == 0 && *stack_need == 1,
                    failure,
                    &lattice,
                    inline_unwind,
                );
                if typed_hot_state && *stack_need == 1 {
                    block_terminated = false;
                    continue;
                }
                if lattice.active {
                    clear_lattice_y(&mut lattice);
                }
                if inline_immediate_y_frame && *stack_need == 1 {
                    emit_inline_allocate_one(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        &lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                let n = builder.ins().iconst(I64, *stack_need as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Allocate,
                    frame_ptr,
                    ctx_ptr,
                    n,
                    zero,
                    zero
                );
                // If allocate returns nonzero: deopt. Keep the lattice live on
                // the success path: `shim_allocate` only touches the Y stack and
                // does not observe X. The deopt path flushes first because the
                // interpreter resumes at the allocate instruction and expects
                // prior X writes to be present in the slab.
                let cont = builder.create_block();
                if lattice.active {
                    let fail = builder.create_block();
                    builder.ins().brif(ret, fail, &[], cont, &[]);
                    builder.seal_block(fail);
                    builder.switch_to_block(fail);
                    store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice);
                    builder.ins().jump(deopt_block, &[]);
                } else {
                    builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                }
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::Deallocate { n } => {
                if block_terminated {
                    continue;
                }
                if typed_hot_state && *n == 1 {
                    adjust_native_stack_words(builder, frame_ptr, -2);
                    clear_lattice_y(&mut lattice);
                    block_terminated = false;
                    continue;
                }
                if inline_immediate_y_frame && *n == 1 {
                    emit_inline_deallocate_one(builder, helper_abi, frame_ptr, ctx_ptr, zero);
                    clear_lattice_y(&mut lattice);
                    block_terminated = false;
                    continue;
                }
                let nv = builder.ins().iconst(I64, *n as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Deallocate,
                    frame_ptr,
                    ctx_ptr,
                    nv,
                    zero,
                    zero
                );
                clear_lattice_y(&mut lattice);
            }

            Instruction::InitYregs { regs } => {
                if block_terminated {
                    continue;
                }
                let nil_ptr = state.pin_literal(Term::nil());
                let np = load_material_address(builder, ctx_ptr, nil_ptr);
                for &yi in regs {
                    let d = builder.ins().iconst(I64, yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveLiteralY,
                        frame_ptr,
                        ctx_ptr,
                        np,
                        d,
                        zero
                    );
                }
            }

            Instruction::GcBif2 {
                fail,
                bif,
                a,
                b,
                dst,
                ..
            }
            | Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum fast path: `erlang:+`/`erlang:-`/`erlang:*` with
                // an X-register destination become inline fixnum-guarded native
                // `iadd`/`isub`/`imul` + an inline fixnum store fast path,
                // skipping the `shim_bif2` BIF dispatch. A guard miss deopts the
                // whole region (a non-fixnum operand is a specialization miss,
                // not a BEAM guard failure); `Mul` also deopts when the product
                // overflows i64 (the interp builds the bignum). Div/Rem stay on
                // the generic path (they raise on a 0 divisor). When the unboxed
                // lattice is active (self-tail loop body), the result is kept
                // raw across the op boundary instead of being re-boxed.
                if let Register::X(dst_x) = dst
                    && let Some(op) = bif_table.int_fast_op(*bif)
                    && matches!(
                        op,
                        IntFastOp::Add
                            | IntFastOp::Sub
                            | IntFastOp::Mul
                            | IntFastOp::Band
                            | IntFastOp::Bor
                            | IntFastOp::Bxor
                    )
                    && let (Some(fa), Some(fb)) =
                        (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    emit_fixnum_arith(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        op,
                        &fa,
                        &fb,
                        *dst_x as usize,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                if let Register::X(dst_x) = dst
                    && let Some(op) = bif_table.int_fast_op(*bif)
                    && let Some(cc) = fixnum_cmp_cc(op)
                    && let (Some(fa), Some(fb)) =
                        (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    emit_fixnum_cmp_bool(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        cc,
                        &fa,
                        &fb,
                        *dst_x as usize,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                // Generic BIF path: the operands are read from the X slab by
                // `shim_bif2`, so any lattice-held value must be flushed first
                // (its slab occupant is stale).
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let (ai, bi) =
                    materialize_two(state, builder, helper_abi, frame_ptr, ctx_ptr, zero, a, b);
                let bif_v = builder.ins().iconst(I64, bif.0 as i64);
                let ab_packed = builder.ins().iconst(I64, ((ai as i64) << 16) | (bi as i64));
                // Allocate a per-call-site scratch slot (A.10 fix): consecutive
                // Bif2/GcBif2 instructions with Y destinations each get a distinct
                // slot so they cannot alias each other's intermediate X-register value.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                // Pack guarded flag into bits 16+ of dst.
                // guarded = fail.0 != 0 (fail label of 0 means unguarded/always-raises).
                let guarded_bit: i64 = if fail.0 != 0 { 1 << 16 } else { 0 };
                let dst_v = builder.ins().iconst(I64, (di as i64) | guarded_bit);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Bif2,
                    frame_ptr,
                    ctx_ptr,
                    bif_v,
                    ab_packed,
                    dst_v
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, *yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::GcBif1 {
                fail, bif, a, dst, ..
            }
            | Instruction::Bif1 { fail, bif, a, dst } => {
                if block_terminated {
                    continue;
                }
                let ai = materialize_one(state, builder, helper_abi, frame_ptr, ctx_ptr, zero, a);
                let bif_v = builder.ins().iconst(I64, bif.0 as i64);
                let av = builder.ins().iconst(I64, ai as i64);
                // Allocate a per-call-site scratch slot (A.10 fix): same counter
                // as Bif2 to keep all BIF-with-Y-dst operations from sharing a slot.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let guarded_bit: i64 = if fail.0 != 0 { 1 << 16 } else { 0 };
                let dst_v = builder.ins().iconst(I64, (di as i64) | guarded_bit);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Bif1,
                    frame_ptr,
                    ctx_ptr,
                    bif_v,
                    av,
                    dst_v
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, *yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::IsEqExact { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 exact integer equality: two classifiable integer
                // operands compare as raw signed i64 values. A non-fixnum slab
                // operand is a specialization miss, so deopt rather than
                // branching to the fail label; exact equality over atoms, floats,
                // and heap terms stays on the interpreter path. This lets
                // self-tail loop headers like `N =:= 0` keep the raw lattice
                // values live instead of flushing every iteration.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::Equal,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, a);
                let be = encode_cmp_operand(state, b);
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsEqExact,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: equal (continue), ret==0: branch to fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsGe { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum comparison fast path (increment 2): both operands
                // fixnum -> inline signed `icmp` + branch, skipping `shim_is_ge`.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::SignedGreaterThanOrEqual,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, a);
                let be = encode_cmp_operand(state, b);
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsGe,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsLt { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum comparison fast path (increment 2): both operands
                // fixnum -> inline signed `icmp` + branch, skipping `shim_is_lt`.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::SignedLessThan,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, a);
                let be = encode_cmp_operand(state, b);
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsLt,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsInteger { fail, src } => {
                if block_terminated {
                    continue;
                }
                // Type-chunk consumer (plumbing Step 2a): when the compiler
                // proved `src` is an integer, the whole runtime test is
                // statically true -- elide it exactly like the
                // `Operand::Literal(t) if t.is_integer()` arm below, generalising
                // that compile-time elision to a proven fact. The side table
                // carries only version-TRUSTED facts (gated at lowering), so a
                // present fact is safe to trust; a wrong fact would be a wrong
                // VALUE, never an unsafe access. The lattice is untouched (a
                // no-op guard neither reads nor perturbs the raw-value tracking,
                // matching the lattice fast-path `continue`s just below).
                if module
                    .operand_type_facts
                    .get(process_source_ip(source_ips, idx), OperandRole::Src)
                    .is_some_and(|f| f.proves_integer())
                {
                    block_terminated = false;
                    continue;
                }
                if lattice.active {
                    match classify_fixnum_operand(src) {
                        Some(FixnumOperand::XReg(i)) if lattice.vals.contains_key(&i) => {
                            block_terminated = false;
                            continue;
                        }
                        Some(FixnumOperand::YReg(i)) if lattice.y_vals.contains_key(&i) => {
                            block_terminated = false;
                            continue;
                        }
                        Some(FixnumOperand::LitValue(_)) => {
                            block_terminated = false;
                            continue;
                        }
                        _ => {}
                    }
                    flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                }
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                match src {
                    Operand::Register(Register::X(x)) => {
                        // Inline fixnum fast path: 3 instructions (load tag +
                        // compare) vs a full C-ABI shim call. The overwhelming
                        // common case (fixnum) takes the fast path; BigInt and
                        // other boxed integers fall back to the shim.
                        let x_base = builder.ins().load(
                            I64,
                            MemFlagsData::trusted(),
                            frame_ptr,
                            X_REGS_OFFSET,
                        );
                        let word = builder.ins().load(
                            I64,
                            MemFlagsData::trusted(),
                            x_base,
                            (*x as usize * 8) as i32,
                        );
                        let tag = builder.ins().band_imm(word, TAG_MASK as i64);
                        let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
                        let pass_block = builder.create_block();
                        let shim_block = builder.create_block();
                        builder.ins().brif(is_fix, pass_block, &[], shim_block, &[]);
                        // Shim fallback: handles BigInt and any other integer
                        // representation that is not a raw fixnum tag.
                        builder.switch_to_block(shim_block);
                        builder.seal_block(shim_block);
                        let e = encode_cmp_operand(state, src);
                        let v_enc = emit_material_operand(builder, ctx_ptr, e);
                        let ret = call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::IsInteger,
                            frame_ptr,
                            ctx_ptr,
                            v_enc,
                            zero,
                            zero
                        );
                        builder.ins().brif(ret, pass_block, &[], fail_block, &[]);
                        builder.switch_to_block(pass_block);
                        builder.seal_block(pass_block);
                        block_terminated = false;
                    }
                    Operand::Literal(t) => {
                        // Compile-time known type: skip the runtime check.
                        if t.is_integer() {
                            block_terminated = false;
                        } else {
                            builder.ins().jump(fail_block, &[]);
                            block_terminated = true;
                        }
                    }
                    _ => {
                        // Y-register or other: original shim path.
                        let e = encode_cmp_operand(state, src);
                        let v_enc = emit_material_operand(builder, ctx_ptr, e);
                        let ret = call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::IsInteger,
                            frame_ptr,
                            ctx_ptr,
                            v_enc,
                            zero,
                            zero
                        );
                        let cont = builder.create_block();
                        builder.ins().brif(ret, cont, &[], fail_block, &[]);
                        builder.seal_block(cont);
                        builder.switch_to_block(cont);
                        block_terminated = false;
                    }
                }
            }

            Instruction::IsAtom { fail, src } => {
                if block_terminated {
                    continue;
                }
                let e = encode_cmp_operand(state, src);
                let v = emit_material_operand(builder, ctx_ptr, e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsAtom,
                    frame_ptr,
                    ctx_ptr,
                    v,
                    zero,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // Additional single-operand type-test predicates. Same shape and
            // codegen as IsInteger / IsAtom: encode the source operand, call
            // the matching predicate shim (which mirrors the interpreter's
            // `dispatch::guards::is_*` semantics exactly -- BEAM-identical), and
            // branch to the fail label when the shim returns 0. The src is
            // encoded with `encode_process_operand` (X / Y / literal); all
            // shims decode it via `decode_operand`, which handles every case.
            // W3b admits `is_tuple` on a Y operand (a Y-saved tuple guard-tested
            // after a call -- the `keywalk` shape); the rest still deopt a
            // Y-register src in the pre-scan, so for those `src` is only ever
            // X / literal, where `encode_process_operand` is byte-identical to
            // the prior `encode_cmp_operand`.
            Instruction::IsPid { fail, src }
            | Instruction::IsList { fail, src }
            | Instruction::IsNil { fail, src }
            | Instruction::IsNonemptyList { fail, src }
            | Instruction::IsTuple { fail, src }
            | Instruction::IsMap { fail, src }
            | Instruction::IsFloat { fail, src }
            | Instruction::IsNumber { fail, src }
            | Instruction::IsBinary { fail, src }
            | Instruction::IsReference { fail, src }
            | Instruction::IsPort { fail, src }
            | Instruction::IsFunction { fail, src }
            | Instruction::IsBoolean { fail, src }
            | Instruction::IsBitstring { fail, src } => {
                if block_terminated {
                    continue;
                }
                let helper = match instr {
                    Instruction::IsPid { .. } => NativeHelper::IsPid,
                    Instruction::IsList { .. } => NativeHelper::IsList,
                    Instruction::IsNil { .. } => NativeHelper::IsNil,
                    Instruction::IsNonemptyList { .. } => NativeHelper::IsNonemptyList,
                    Instruction::IsTuple { .. } => NativeHelper::IsTuple,
                    Instruction::IsMap { .. } => NativeHelper::IsMap,
                    Instruction::IsFloat { .. } => NativeHelper::IsFloat,
                    Instruction::IsNumber { .. } => NativeHelper::IsNumber,
                    Instruction::IsBinary { .. } => NativeHelper::IsBinary,
                    Instruction::IsReference { .. } => NativeHelper::IsReference,
                    Instruction::IsPort { .. } => NativeHelper::IsPort,
                    Instruction::IsFunction { .. } => NativeHelper::IsFunction,
                    Instruction::IsBoolean { .. } => NativeHelper::IsBoolean,
                    Instruction::IsBitstring { .. } => NativeHelper::IsBitstring,
                    // The outer pattern restricts `instr` to exactly the
                    // type-test variants above; no other case is reachable.
                    _ => unreachable!("type-test arm reached with non-type-test instruction"),
                };
                let e = encode_process_operand(state, src);
                let v = emit_material_operand(builder, ctx_ptr, e);
                let ret = call_helper!(
                    builder, helper_abi, helper, frame_ptr, ctx_ptr, v, zero, zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: predicate holds (continue), ret==0: branch to fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_function2 {fail, src, arity}` -- a fun of EXACTLY `arity` args.
            // Two-operand: both `src` and the literal-`Int` `arity` ride the
            // standard operand encoding and are decoded in `shim_is_function2`.
            // The pre-scan deopts a Y-register src/arity (encode_cmp_operand
            // handles only X-reg + literal), so here both are X/literal.
            Instruction::IsFunction2 { fail, src, arity } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let ar_e = encode_cmp_operand(state, arity);
                let av = emit_material_operand(builder, ctx_ptr, ar_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsFunction2,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `test_arity {fail, src, arity}` -- src is a tuple of EXACTLY
            // `arity` elements (a view-only length check; no element access ->
            // no GC safepoint). `arity` is the instruction's literal `u32` field,
            // passed straight as the shim's third argument. W3b admits a
            // Y-register src (the `keywalk` shape's post-call `test_arity {y}`);
            // `encode_process_operand` routes X / Y / literal, and
            // `shim_test_arity` decodes all three via `decode_operand`.
            Instruction::TestArity { fail, src, arity } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_process_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let av = builder.ins().iconst(I64, *arity as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::TestArity,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // Read-only data access (S1a): read one element out of a tuple/cons
            // into an X-register. Alloc-free -> no GC safepoint. On a shape
            // mismatch the shim returns 1 and we branch to deopt_block: the
            // runtime re-runs the leaf function in the interpreter from the
            // original args, raising the faithful badmatch/badarg. Y src/dst are
            // deopted by the pre-scan, so dst is always an X-register here.
            Instruction::GetTupleElement { src, index, dst } => {
                if block_terminated {
                    continue;
                }
                // W3: a Y-register src decodes directly (`encode_process_operand`
                // -> the shim's `decode_operand` reads a Y slot); a Y-register dst
                // is written into a per-call-site scratch X slot, then copied to
                // its Y slot via `shim_move_x_y` -- the identical shim-spill
                // mechanic get_list/put_list already ship, applied to the tuple
                // read.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let src_e = encode_process_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let iv = builder.ins().iconst(I64, *index as i64);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetTupleElement,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    iv,
                    dv
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, i64::from(*yi));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::GetHd { src, dst } | Instruction::GetTl { src, dst } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let helper = match instr {
                    Instruction::GetHd { .. } => NativeHelper::GetHd,
                    Instruction::GetTl { .. } => NativeHelper::GetTl,
                    _ => unreachable!("outer pattern restricts to GetHd/GetTl"),
                };
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder, helper_abi, helper, frame_ptr, ctx_ptr, sv, dv, zero
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::GetList { src, hd, tl } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                // Pack (hd << 32) | tl into one argument slot; each 32-bit field
                // carries a Y-destination flag in its top bit (recursion mode's
                // saved-head cons pattern writes the head to a Y slot). The leaf
                // path only reaches here with X destinations, so the flag is
                // clear there and the shim takes the X-write arm.
                let packed =
                    ((encode_get_list_dst(*hd) as u64) << 32) | (encode_get_list_dst(*tl) as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetList,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    pv,
                    zero
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_map_elements {fail, src, [(key, dst)]}` -- ALL-OR-NOTHING
            // multi-key map read. The (key, dst) pairs are retained FLAT
            // (`[key_enc, dst_idx, ...]`); the shim resolves all keys (across both
            // map reps), writes all on success (ret 0 -> continue) or branches to
            // fail on any miss / non-map (ret 1). View-only -> no GC safepoint.
            // Y src / key / dst deopted by the pre-scan.
            // `has_map_fields {fail, src, [key]}` -- a guard: src is a map with
            // EVERY key present (continue) else fail. View-only -> no GC
            // safepoint. Keys project to a runtime `&[u64]` slice. Y src/key deopted.
            Instruction::HasMapFields { fail, src, keys } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let encs: Vec<MaterialOperand> =
                    keys.iter().map(|k| encode_cmp_operand(state, k)).collect();
                let count = keys.len() as u64;
                let kptr = state.pin_encodings(encs);
                let kpv = load_material_address(builder, ctx_ptr, kptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::HasMapFields,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    kpv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: all keys present (continue); ret==0: miss/non-map -> fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::GetMapElements { fail, src, pairs } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(pairs.len() * 2);
                for (key_op, dst) in pairs {
                    let ke = encode_cmp_operand(state, key_op);
                    let di = match dst {
                        Register::X(i) => *i as u64,
                        Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                    };
                    flat.push(ke);
                    flat.push(MaterialOperand::immediate(di));
                }
                let count = pairs.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetMapElements,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    pv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==0: all keys found (continue); ret==1: miss/non-map -> fail.
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // --- Native-record READ / type-test opcodes (OTP 29 typed records).
            // Each calls a shim that reads the record instance via the interp's own
            // `dreamvm-term` accessors (mirrors `op_is_*` / `op_get_record_*`); all
            // are view-only (a dst write only on clean success) -> no GC safepoint.
            // `put_record` (opcode 189, construction) allocates and stays on the
            // interpreter DEOPT path (`unsupported_name` -> "PutRecord-alloc").
            //
            // `is_any_native_record {fail, src}` -- guard: src is a native record.
            Instruction::IsAnyNativeRecord { fail, src } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsAnyNativeRecord,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    zero,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: is a record (continue); ret==0: not a record -> fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_native_record {fail, rec, module, name}` -- guard: rec is the
            // native record `name` defined in `module`. module/name ride the
            // literal-operand encoding (material-backed atom `Term`s), decoded in the shim.
            Instruction::IsNativeRecord {
                fail,
                rec,
                module: rec_module,
                name,
            } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, rec);
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let mod_e = encode_cmp_operand(state, rec_module);
                let mv = emit_material_operand(builder, ctx_ptr, mod_e);
                let name_e = encode_cmp_operand(state, name);
                let nv = emit_material_operand(builder, ctx_ptr, name_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsNativeRecord,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    mv,
                    nv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_record_elements {fail, rec, [(field, dst)]}` -- ALL-OR-NOTHING
            // multi-field read. Field atoms + dst indices are retained FLAT
            // (`[field_enc, dst_idx, ...]`); ret 0 -> all written (continue),
            // ret 1 -> non-record / missing field -> branch to fail (no writes).
            // Same shape as `get_map_elements`.
            Instruction::GetRecordElements {
                fail,
                rec,
                elements,
            } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, rec);
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(elements.len() * 2);
                for (field_op, dst) in elements {
                    let fe = encode_cmp_operand(state, field_op);
                    let di = match dst {
                        Register::X(i) => *i as u64,
                        Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                    };
                    flat.push(fe);
                    flat.push(MaterialOperand::immediate(di));
                }
                let count = elements.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetRecordElements,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    pv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==0: all fields found (continue); ret==1: miss/non-record -> fail.
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_record_accessible {fail, rec, scope}` -- guard: rec's fields are
            // accessible in `scope` (external -> exported; wildcard -> exported or
            // same-module). scope is an atom literal; the shim reads the current
            // module name from `JitFrame.module`.
            Instruction::IsRecordAccessible { fail, rec, scope } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, rec);
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let scope_e = encode_cmp_operand(state, scope);
                let scv = emit_material_operand(builder, ctx_ptr, scope_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsRecordAccessible,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    scv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_record_field {fail, rec, id, field, dst}` -- single-field read.
            // id + field are retained FLAT as `[id_enc, field_enc]`; ret 0 -> dst written
            // (continue), ret 1 -> non-record / id-mismatch / missing field ->
            // DEOPT (the interpreter re-runs and raises badrecord/badfield or
            // branches to `fail`). Pure up to the single success write, so the
            // whole-region re-run is sound -- same deopt-on-failure discipline as
            // `get_tuple_element`. `fail` is handled by the interpreter on re-run,
            // so the codegen ignores it and deopts uniformly on any failure.
            Instruction::GetRecordField {
                fail: _,
                rec,
                id,
                field,
                dst,
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let rec_e = encode_cmp_operand(state, rec);
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let id_e = encode_cmp_operand(state, id);
                let field_e = encode_cmp_operand(state, field);
                let idf_ptr = state.pin_encodings(vec![id_e, field_e]);
                let iv = load_material_address(builder, ctx_ptr, idf_ptr);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetRecordField,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    iv,
                    dv
                );
                let cont = builder.create_block();
                // ret==1: any failure -> deopt; ret==0: dst written -> continue.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `put_list {head, tail, dst}` -- allocate `[head | tail]` into the
            // arena (S1b). SAFE without a stack map: DREAM's GC is slot-boundary
            // only, so this allocation is identical to the interpreter's -- it
            // bumps the same slot-collected arena. Always succeeds, so no branch.
            // Y operands deopted by the pre-scan.
            Instruction::PutList { head, tail, dst } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                // `encode_process_operand` handles a Y-register source (the
                // saved-head cons pattern, e.g. sieve's final
                // `put_list {y,0},{x,0},{x,0}`); it is identical to
                // `encode_cmp_operand` for X and literal operands, and the shim's
                // `decode_operand` already reads Y via the Y flag.
                let he = encode_process_operand(state, head);
                let te = encode_process_operand(state, tail);
                let hv = emit_material_operand(builder, ctx_ptr, he);
                let tv = emit_material_operand(builder, ctx_ptr, te);
                let dv = builder.ins().iconst(I64, di as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutList,
                    frame_ptr,
                    ctx_ptr,
                    hv,
                    tv,
                    dv
                );
            }

            // `put_tuple {dst, elements}` -- allocate a tuple (S1b). The element
            // operand encodings project to a runtime `&[u64]` slice (one per element);
            // the shim decodes each + builds the tuple. `packed = (count << 32) |
            // dst`. Always succeeds (no branch). Y operands deopted by the pre-scan.
            Instruction::PutTuple { dst, elements } => {
                if block_terminated {
                    continue;
                }
                // W3: a Y-register element decodes directly (always encode via
                // `encode_process_operand`, which handles X/Y/literal -- the shim's
                // `decode_operand` reads a Y slot); a Y-register dst is built into a
                // scratch X slot then copied to its Y slot via `shim_move_x_y`. The
                // elements are read before the dst write, so a `put_tuple {y0},
                // [y0, ..]` (build into the same Y it reads) is correct.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let encs: Vec<MaterialOperand> = elements
                    .iter()
                    .map(|e| encode_process_operand(state, e))
                    .collect();
                let count = encs.len() as u64;
                let eptr = state.pin_encodings(encs);
                let epv = load_material_address(builder, ctx_ptr, eptr);
                let packed = (count << 32) | (di as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutTuple,
                    frame_ptr,
                    ctx_ptr,
                    epv,
                    pv,
                    zero
                );
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, i64::from(*yi));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            // bs_start_match3 / bs_start_match4: seed or resume the match context
            // in `dst` from `src`. `shim_bs_start_match` returns 0 on success, 1
            // when `src` is not a bitstring (branch to the opcode's fail label).
            // The lattice is flushed first so the fail path (e.g. the fall-through
            // function clause) reads live accumulator values from the slab.
            Instruction::BsStartMatch3 { fail, src, dst, .. }
            | Instruction::BsStartMatch4 { fail, src, dst, .. } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let src_enc = encode_process_operand(state, src);
                let dst_enc = encode_register(*dst);
                let src_v = emit_material_operand(builder, ctx_ptr, src_enc);
                let dst_v = builder.ins().iconst(I64, dst_enc as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsStartMatch,
                    frame_ptr,
                    ctx_ptr,
                    src_v,
                    dst_v,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret == 0: context seeded/resumed -> continue; else -> fail.
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            // bs_match: advance the match context in `ctx` through the retained
            // command list. `shim_bs_match` returns 0 (matched -> continue), 1
            // (a command mismatched -> branch to fail), or 2 (the register held
            // no match context, a bytecode-invariant violation -> deopt; sets
            // JITFRAME_DEOPT). The lattice is flushed first (as for bs_start_match).
            Instruction::BsMatch {
                fail,
                ctx,
                commands,
            } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ctx_enc = encode_process_operand(state, ctx);
                let (cmds_ptr, cmds_len) = state.pin_bs_commands(commands.clone());
                let ctx_v = emit_material_operand(builder, ctx_ptr, ctx_enc);
                let cptr_v = load_material_address(builder, ctx_ptr, cmds_ptr);
                let clen_v = builder.ins().iconst(I64, cmds_len as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsMatch,
                    frame_ptr,
                    ctx_ptr,
                    ctx_v,
                    cptr_v,
                    clen_v
                );
                // ret == 2: invariant violation -> deopt (status already set).
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);
                // ret == 0: matched -> continue; ret == 1: mismatch -> fail label.
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            // bs_get_binary2: the standalone register-sized / all-remaining
            // sub-binary extract (`Chunk:Len/binary`, the length-prefixed shape).
            // `shim_bs_get_binary2` advances the context in `ms` and commits the
            // sub-binary to `dst`, mirroring the interpreter's `get_binary2`.
            // Returns 0 (matched -> continue), 1 (shortfall / negative size ->
            // fail label), 2 (not a context / non-integer size -> deopt).
            Instruction::BsGetBinary2 {
                fail,
                ms,
                size,
                size_all,
                unit,
                dst,
                ..
            } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ms_enc = encode_process_operand(state, ms);
                let size_enc = encode_process_operand(state, size);
                let dst_enc = encode_register(*dst);
                let packed = dst_enc | (u64::from(*unit) << 32) | (u64::from(*size_all) << 48);
                let ms_v = emit_material_operand(builder, ctx_ptr, ms_enc);
                let sz_v = emit_material_operand(builder, ctx_ptr, size_enc);
                let pk_v = builder.ins().iconst(I64, packed as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsGetBinary2,
                    frame_ptr,
                    ctx_ptr,
                    ms_v,
                    sz_v,
                    pk_v
                );
                // ret == 2: invariant violation -> deopt (status already set).
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);
                // ret == 0: matched -> continue; ret == 1: fail label.
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::LoopRec { fail, dst } => {
                if block_terminated {
                    continue;
                }
                let Register::X(dst_x) = dst else {
                    unreachable!("process pre-scan deopts LoopRec Y dst")
                };
                let dst_v = builder.ins().iconst(I64, i64::from(*dst_x));
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessLoopRecPeek,
                    frame_ptr,
                    ctx_ptr,
                    dst_v,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                let is_empty = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_empty, fail_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::LoopRecEnd { start } => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessLoopRecEnd,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                charge_reductions(builder, frame_ptr, 1);
                let fc = builder
                    .ins()
                    .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
                let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                let Some((resume_ip, resume_y_len)) =
                    process_label_resume(instrs, source_ips, y_depth, *start)
                else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let spent_block = push_process_exit_block(
                    builder,
                    &mut process_exit_blocks,
                    resume_ip,
                    resume_y_len,
                    ProcessExitStep::Continue,
                );
                let loop_block = label_or_deopt(&*state, *start, inst_id, deopt_block);
                builder.ins().brif(spent, spent_block, &[], loop_block, &[]);
                block_terminated = true;
            }

            Instruction::RemoveMessage => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessRemoveMessage,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let cont = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::Send => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessSend,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let cont = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::Wait { start } => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessWaitDrain,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                let Some((resume_ip, _)) =
                    process_label_resume(instrs, source_ips, y_depth, *start)
                else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let wait_block = push_process_exit_block(
                    builder,
                    &mut process_exit_blocks,
                    resume_ip,
                    process_y_len(y_depth, idx),
                    ProcessExitStep::Wait,
                );
                builder.ins().jump(wait_block, &[]);
                block_terminated = true;
            }

            // `put_map_assoc` / `put_map_exact {fail, src, dst, [(key, val)]}` --
            // build a new map from `src` (S1b-class allocating). The JIT handles
            // ONLY the small `Map` rep (sorted-Vec merge); `HamtMap` (off-heap
            // C1.6 insert discipline), a non-map src, and (for exact) a missing
            // key all DEOPT to the interpreter (ret 1 -> deopt_block; put_map_* is
            // pure, so the re-run is sound). The (key, val) pairs are retained FLAT.
            Instruction::PutMapAssoc {
                src, dst, pairs, ..
            }
            | Instruction::PutMapExact {
                src, dst, pairs, ..
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(pairs.len() * 2);
                for (key_op, val_op) in pairs {
                    flat.push(encode_cmp_operand(state, key_op));
                    flat.push(encode_cmp_operand(state, val_op));
                }
                let count = pairs.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let packed = (count << 32) | (di as u64);
                let pkv = builder.ins().iconst(I64, packed as i64);
                let helper = match instr {
                    Instruction::PutMapAssoc { .. } => NativeHelper::PutMapAssoc,
                    Instruction::PutMapExact { .. } => NativeHelper::PutMapExact,
                    _ => unreachable!("outer pattern restricts to PutMap{{Assoc,Exact}}"),
                };
                let ret =
                    call_helper!(builder, helper_abi, helper, frame_ptr, ctx_ptr, sv, pv, pkv);
                let cont = builder.create_block();
                // ret==0: handled (small Map); ret==1: HamtMap/non-map/miss -> deopt.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `put_record {fail, id, src, dst, updates}` (OTP 29 record
            // construction) -- allocate a native record and write it to `dst`
            // (S1b-class allocating, GC-safe for the same slot-boundary reason as
            // `put_tuple`). The shim reuses the interpreter's OWN construction core
            // (`build_created_record` / `build_updated_record`), constructing when
            // the definition resolves from the executing module and the build
            // succeeds; it DEOPTS (ret 1) on a foreign external id, an
            // unknown/non-exported/malformed definition, a badfield/novalue, or a
            // non-record update src -- the interpreter re-runs and reproduces the
            // exact result or `badrecord`/`badfield`/`novalue`. Pure up to the
            // single success write, so the whole-region re-run is sound (same as
            // `get_record_field`). `id`/`src` are retained FLAT as `[id_enc, src_enc]`;
            // the `(field, value)` updates are retained FLAT; `packed = (count << 32) |
            // dst`. Y operands deopted by the pre-scan.
            Instruction::PutRecord {
                id,
                src,
                dst,
                updates,
                ..
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let id_e = encode_cmp_operand(state, id);
                let src_e = encode_cmp_operand(state, src);
                let idsrc_ptr = state.pin_encodings(vec![id_e, src_e]);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(updates.len() * 2);
                for (field_op, val_op) in updates {
                    flat.push(encode_cmp_operand(state, field_op));
                    flat.push(encode_cmp_operand(state, val_op));
                }
                let count = updates.len() as u64;
                let ups_ptr = state.pin_encodings(flat);
                let upv = load_material_address(builder, ctx_ptr, ups_ptr);
                let packed = (count << 32) | (di as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                let isv = load_material_address(builder, ctx_ptr, idsrc_ptr);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutRecord,
                    frame_ptr,
                    ctx_ptr,
                    upv,
                    pv,
                    isv
                );
                let cont = builder.create_block();
                // ret==0: record built + written; ret==1: any failure -> deopt.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_tagged_tuple {fail, src, arity, tag}` -- a tuple of `arity`
            // whose element 0 is the atom `tag` (a guard; branches to fail on
            // mismatch). View-only -> no GC safepoint. The tag atom rides the
            // literal-operand encoding (a material-backed `Term`). Y src deopted by the
            // pre-scan.
            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let av = builder.ins().iconst(I64, *arity as i64);
                let tag_e = encode_cmp_operand(
                    state,
                    &Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(
                        tag.clone(),
                    ))),
                );
                let tv = emit_material_operand(builder, ctx_ptr, tag_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsTaggedTuple,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    tv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `select_tuple_arity {src, fail, [(arity, label)]}` -- a multi-way
            // branch on a tuple's arity. Mirrors `SelectVal`: the case arities
            // are retained as `Term::int(arity)` so the shared `(Term, u32)`
            // material/decode machinery applies; the shim returns the matching label
            // (or `fail`), then the same dispatch chain branches on it. View-only
            // (reads the tuple arity, no element access) -> no GC safepoint.
            Instruction::SelectTupleArity { src, fail, cases } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let case_pairs: Vec<(Term, u32)> = cases
                    .iter()
                    .map(|(a, l)| (Term::int(*a as i64), l.0))
                    .collect();
                let cases_len = case_pairs.len();
                let cptr = state.pin_cases(case_pairs);
                let cpv = load_material_address(builder, ctx_ptr, cptr);
                let fail_n = fail.0 as u64;
                let packed = ((cases_len as u64) << 32) | fail_n;
                let pv = builder.ins().iconst(I64, packed as i64);
                let target = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::SelectTupleArity,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    cpv,
                    pv
                );

                // Dispatch on the returned label number (same chain as SelectVal).
                let mut lbls: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
                lbls.push(fail.0);
                lbls.sort();
                lbls.dedup();
                for &lbl_n in &lbls {
                    let check = builder.ins().iconst(I64, lbl_n as i64);
                    let eq = builder.ins().icmp(IntCC::Equal, target, check);
                    let tgt_block = if lbl_n == 0 {
                        deopt_block
                    } else {
                        *state
                            .label_blocks
                            .get(&(inst_id, lbl_n))
                            .unwrap_or(&deopt_block)
                    };
                    let next = builder.create_block();
                    builder.ins().brif(eq, tgt_block, &[], next, &[]);
                    builder.seal_block(next);
                    builder.switch_to_block(next);
                    block_terminated = false;
                }
                if !block_terminated {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                }
            }

            Instruction::SelectVal { src, fail, cases } => {
                if block_terminated {
                    continue;
                }
                if let Some(select_cases) = small_int_select_cases(cases)
                    && let Some(src) = classify_fixnum_operand(src)
                {
                    emit_small_int_select_val(
                        builder,
                        frame_ptr,
                        deopt_block,
                        &*state,
                        inst_id,
                        fail,
                        &select_cases,
                        &src,
                        &lattice,
                        typed_hot_state.then_some(&typed_label_y_lens),
                        &mut typed_budget,
                        typed_cont_len,
                    );
                    block_terminated = true;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let src_e = encode_cmp_operand(state, src);
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let case_pairs: Vec<(Term, u32)> = cases
                    .iter()
                    .map(|(t, l)| (t.as_term().clone(), l.0))
                    .collect();
                let cases_len = case_pairs.len();
                let cptr = state.pin_cases(case_pairs);
                let cpv = load_material_address(builder, ctx_ptr, cptr);
                let fail_n = fail.0 as u64;
                let packed = ((cases_len as u64) << 32) | fail_n;
                let pv = builder.ins().iconst(I64, packed as i64);
                let target = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::SelectVal,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    cpv,
                    pv
                );

                // Dispatch on the returned label number.
                // Collect all possible target labels.
                let mut lbls: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
                lbls.push(fail.0);
                lbls.sort();
                lbls.dedup();

                for &lbl_n in &lbls {
                    let check = builder.ins().iconst(I64, lbl_n as i64);
                    let eq = builder.ins().icmp(IntCC::Equal, target, check);
                    let tgt_block = if lbl_n == 0 {
                        deopt_block
                    } else {
                        *state
                            .label_blocks
                            .get(&(inst_id, lbl_n))
                            .unwrap_or(&deopt_block)
                    };
                    let next = builder.create_block();
                    builder.ins().brif(eq, tgt_block, &[], next, &[]);
                    builder.seal_block(next);
                    builder.switch_to_block(next);
                    block_terminated = false;
                }
                // Unreachable fallthrough: jump to deopt.
                if !block_terminated {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                }
            }

            Instruction::Swap { a, b } => {
                if block_terminated {
                    continue;
                }
                match (a, b) {
                    (Register::X(ai), Register::X(bi)) => {
                        if lattice.active {
                            let ai = *ai as usize;
                            let bi = *bi as usize;
                            if let (Some(&av), Some(&bv)) =
                                (lattice.vals.get(&ai), lattice.vals.get(&bi))
                            {
                                let a_lower = lattice.x_lower_bounds.get(&ai).copied();
                                let b_lower = lattice.x_lower_bounds.get(&bi).copied();
                                set_lattice_x_with_lower(&mut lattice, ai, bv, b_lower);
                                set_lattice_x_with_lower(&mut lattice, bi, av, a_lower);
                                block_terminated = false;
                                continue;
                            }
                            flush_lattice(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                &mut lattice,
                            );
                        }
                        let av = builder.ins().iconst(I64, *ai as i64);
                        let bv = builder.ins().iconst(I64, *bi as i64);
                        let tmp = builder.ins().iconst(I64, 1019i64);
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            av,
                            tmp,
                            zero
                        );
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            bv,
                            av,
                            zero
                        );
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            tmp,
                            bv,
                            zero
                        );
                    }
                    _ => {
                        // W3: a swap where at least one operand is a Y-register.
                        // Route uniformly through two scratch X slots (1019/1020):
                        // copy each operand into a scratch, then write each scratch
                        // to the OTHER operand. Covers X<->Y, Y<->X, and Y<->Y with
                        // the existing move shims (there is no move_y_y, so Y->Y
                        // goes via a scratch anyway). Flush the lattice first: a Y
                        // operand is never lattice-held, but the X operand of an
                        // X<->Y swap might be, and the shims read the slab.
                        if lattice.active {
                            flush_lattice(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                &mut lattice,
                            );
                        }
                        const SWAP_T_A: i64 = 1019;
                        const SWAP_T_B: i64 = 1020;
                        // Step 1/2: copy each operand into its scratch X slot.
                        for (reg, scratch) in [(a, SWAP_T_A), (b, SWAP_T_B)] {
                            let (shim, src) = match reg {
                                Register::X(i) => (NativeHelper::MoveXX, i64::from(*i)),
                                Register::Y(i) => (NativeHelper::MoveYX, i64::from(*i)),
                            };
                            let sv = builder.ins().iconst(I64, src);
                            let dv = builder.ins().iconst(I64, scratch);
                            call_helper!(
                                builder, helper_abi, shim, frame_ptr, ctx_ptr, sv, dv, zero
                            );
                        }
                        // Step 3/4: write each scratch to the OTHER operand.
                        for (scratch, reg) in [(SWAP_T_B, a), (SWAP_T_A, b)] {
                            let (shim, dst) = match reg {
                                Register::X(i) => (NativeHelper::MoveXX, i64::from(*i)),
                                Register::Y(i) => (NativeHelper::MoveXY, i64::from(*i)),
                            };
                            let sv = builder.ins().iconst(I64, scratch);
                            let dv = builder.ins().iconst(I64, dst);
                            call_helper!(
                                builder, helper_abi, shim, frame_ptr, ctx_ptr, sv, dv, zero
                            );
                        }
                        block_terminated = false;
                    }
                }
            }

            // `call {arity, label}` -- a non-tail local call. Two lowerings:
            //
            // S3d NATIVE CALL (label in `native_map`): emit a real Cranelift
            // `call` to the callee's already-compiled native entry, threading
            // this function's `frame_ptr`/`ctx_ptr` so the callee runs over the
            // SAME `JitFrame` (shared X bank + Y-stack) -- register-transparent,
            // no arg marshalling. The callee returns a status; on nonzero we
            // PROPAGATE the exact status up (`return_(status)`), so the OUTERMOST
            // `execute_jit` handles it: DEOPT re-runs the outermost from saved
            // args (sound because the whole tree is pure), EXCEPTION is reclaimed
            // there (no `exception_ptr` leak). The seam frame setup is paid once
            // at the outermost entry, not per call -- the caller-fold win.
            //
            // S3a INLINE (otherwise): splice the callee body into this region
            // (register-transparent, reads args from X, writes X0). The pre-scan
            // proved every inlined callee is JIT-able; the `None` arm is
            // defensive (deopt rather than emit a bad call).
            Instruction::Call { label, arity } => {
                if block_terminated {
                    continue;
                }
                // `arity` is consumed only by the recursion-mode `debug_assert`
                // below (compiled out in release); bind it off so the leaf path
                // does not warn.
                let _ = arity;
                // RECURSION MODE member-call (Shape-1 / SCC). Admission
                // guarantees every `Call` here targets an SCC member (the head
                // itself for `|S|=1` self-recursion, or a partner for mutual
                // recursion). The body's per-block charge already billed this
                // activation; if the budget is spent, UNWIND at this call
                // (`resume_ip = call_ip`, so the interp re-executes the call,
                // re-entering the JIT with a fresh burst or yielding). Otherwise
                // native-call the member (shared frame --
                // args are already staged in X); a non-OK callee status is a
                // propagated unwind, so spill THIS activation's frame at
                // `resume_ip = call_ip + 1` (continue past the call once the
                // callee's result returns) and return `JITFRAME_UNWIND`.
                if let Some(rec) = rec.as_ref() {
                    // NON-MEMBER native call-out (e.g. sieve's list-comprehension
                    // helper). `plan_recursion_call_outs` guarantees the callee is
                    // SINGLE-SHOT: it returns `JITFRAME_OK` with its result in X0,
                    // `JITFRAME_UNWIND` after spilling its own resume-inside
                    // activation at a failed heap reservation, or a deopt having
                    // made NO observable progress. Budget exhaustion (the
                    // interpreter yields at the call boundary) and a callee deopt
                    // UNWIND at THIS call's ip via the shadowed per-instruction
                    // `deopt_block` (which spills THIS activation's Y frame at
                    // `resume_ip = call_ip` + drains the continuation stack), so
                    // the interpreter re-executes the whole call -- identical to
                    // any other recursion-mode guard-failure deopt, hence
                    // reduction- and result-correct.
                    //
                    // A callee `JITFRAME_UNWIND` is DIFFERENT: the callee already
                    // spilled a frame that resumes INSIDE its body, so it WILL
                    // complete via that frame and return its result to X0. This
                    // activation must therefore continue PAST the call (the
                    // member-call propagation pattern below). Re-executing the
                    // call at its own ip would re-enter the callee with the
                    // callee's RESULT already in X0 -- the dialyzer
                    // `erl_types:t_atom/1` double-wrap miscompile
                    // (`{c,atom,[alias],unknown}` fed back into `t_atom`).
                    if !rec.members.contains_key(&label.0) {
                        let callee = native_map.get(&label.0).expect(
                            "a non-member recursion call must be planned as a native call-out",
                        );
                        let fc = builder.ins().load(
                            I32,
                            MemFlagsData::trusted(),
                            frame_ptr,
                            FCALLS_OFFSET,
                        );
                        let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                        let spent_blk = builder.create_block();
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: rec_source_ip(rec, idx, source_ips) as i64,
                            y_len: y_depth.get(idx).copied().unwrap_or(0) as i64,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                        let do_call = builder.create_block();
                        builder.ins().brif(spent, spent_blk, &[], do_call, &[]);
                        builder.seal_block(do_call);
                        builder.switch_to_block(do_call);
                        // Native call over the shared frame (args already in X).
                        let callee_ctx =
                            load_local_context(builder, ctx_ptr, callee.context_ordinal);
                        let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                        let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                        let status = builder.inst_results(call)[0];
                        let non_ok = builder.create_block();
                        let cont_block = builder.create_block();
                        // status != OK -> classify below; OK -> continue.
                        builder.ins().brif(status, non_ok, &[], cont_block, &[]);
                        builder.seal_block(non_ok);
                        builder.switch_to_block(non_ok);
                        // UNWIND -> spill OUR frame continuing past the call
                        // (the callee resumes and returns through its own
                        // spilled frame); anything else -> no-progress deopt,
                        // re-execute the call from the interpreter.
                        let prop_blk = builder.create_block();
                        let prop_ip = rec_source_ip_after(rec, idx, source_ips) as i64;
                        let prop_len = y_depth
                            .get(idx + 1)
                            .copied()
                            .unwrap_or_else(|| y_depth.get(idx).copied().unwrap_or(0))
                            as i64;
                        unwind_blocks.push(PendingUnwindBlock {
                            block: prop_blk,
                            resume_ip: prop_ip,
                            y_len: prop_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                        let is_unwind = builder.ins().icmp_imm(
                            IntCC::Equal,
                            status,
                            i64::from(JITFRAME_UNWIND),
                        );
                        builder
                            .ins()
                            .brif(is_unwind, prop_blk, &[], deopt_block, &[]);
                        builder.seal_block(cont_block);
                        builder.switch_to_block(cont_block);
                        block_terminated = false;
                        continue;
                    }
                    let (member_fid, member_arity, member_ctx_ordinal) = *rec
                        .members
                        .get(&label.0)
                        .expect("recursion admission admits only SCC-member calls");
                    debug_assert!(
                        *arity == member_arity,
                        "a member call's arity must match the member's arity"
                    );
                    // CFG-exact reduction accounting (mirrors the S3b backedge). The
                    // per-block charge at the top of the loop already decremented
                    // `frame.fcalls` for every instruction on THIS activation's taken
                    // path -- this `Call` included (`StandardCost::cost(Call) == 1`) --
                    // so the budget now reflects the activation's exact interpreter
                    // cost. Here we merely CHECK it: budget spent (`fcalls <= 0`) ->
                    // UNWIND at this call (`resume_ip = call_ip`, so the interpreter
                    // re-executes the call, re-entering the JIT with a fresh burst or
                    // yielding). The interpreter yields the SAME way -- it charges the
                    // instruction then yields at `fcalls <= 0`, resuming at (and
                    // re-charging) that instruction -- so the native run and the
                    // interpreter consume identical reductions, boundary included.
                    // The former flat `iter_cost`-per-call charge over-billed a
                    // multi-call / branchy body, diverging the JIT's reduction count
                    // from the interpreter's; every activation still charges >= 1 (the
                    // call's own cost), so the budget bounds the recursion depth.
                    let typed_fused_call =
                        typed_hot_state && rec.fused_call_labels.contains(&label.0);
                    let fused_site = rec.fused_call_labels.contains(&label.0).then(|| {
                        continuation_sites
                            .get(&idx)
                            .copied()
                            .expect("fused call pre-scan must allocate a continuation")
                    });
                    let typed_arg = typed_fused_call.then(|| {
                        lattice.vals.get(&0).copied().unwrap_or_else(|| {
                            emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0)
                        })
                    });
                    let typed_payload = typed_fused_call.then(|| {
                        *lattice
                            .y_vals
                            .get(&0)
                            .expect("typed fused call must have saved Y0 payload")
                    });
                    let fc = if typed_fused_call {
                        typed_budget.value(builder)
                    } else {
                        builder
                            .ins()
                            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
                    };
                    let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                    // Budget-spent unwind: spill at the call ip (re-execute it).
                    let spent_blk = builder.create_block();
                    let spent_ip = rec_source_ip(rec, idx, source_ips) as i64;
                    let spent_len = y_depth.get(idx).copied().unwrap_or(0) as i64;
                    let native_spent_blk = typed_fused_call.then(|| {
                        let block = builder.create_block();
                        builder.append_block_param(block, I64);
                        if spent_len > 0 {
                            builder.append_block_param(block, I64);
                        }
                        builder.append_block_param(block, I32);
                        builder.append_block_param(block, I64);
                        let site = fused_site.expect("typed fused call must have continuation");
                        native_yield_blocks.push(PendingNativeYieldBlock {
                            block,
                            fallback_block: spent_blk,
                            target_label: i64::from(label.0),
                            cont_id: site.id,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                        });
                        block
                    });
                    if typed_fused_call {
                        builder.append_block_param(spent_blk, I64);
                        if spent_len > 0 {
                            builder.append_block_param(spent_blk, I64);
                        }
                        builder.append_block_param(spent_blk, I32);
                        builder.append_block_param(spent_blk, I64);
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::TypedCurrent,
                        });
                    } else {
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                    }
                    let do_call = builder.create_block();
                    let spent_args: Vec<BlockArg> = if typed_fused_call {
                        let mut args = vec![BlockArg::from(
                            typed_arg.expect("typed fused call must have raw arg"),
                        )];
                        if spent_len > 0 {
                            args.push(BlockArg::from(
                                typed_payload.expect("typed fused call must have raw payload"),
                            ));
                        }
                        args.push(BlockArg::from(typed_budget.value(builder)));
                        args.push(BlockArg::from(typed_hot_cont_len_value(typed_cont_len)));
                        args
                    } else {
                        Vec::new()
                    };
                    let spent_target = native_spent_blk.unwrap_or(spent_blk);
                    builder
                        .ins()
                        .brif(spent, spent_target, &spent_args, do_call, &[]);
                    builder.seal_block(do_call);
                    builder.switch_to_block(do_call);
                    if rec.fused_call_labels.contains(&label.0) {
                        let site = fused_site.expect("fused call must have continuation");
                        if typed_fused_call {
                            let arg = typed_arg.expect("typed fused call must have raw arg");
                            let payload =
                                typed_payload.expect("typed fused call must have raw payload");
                            let payload_lower = lattice.y_lower_bounds.get(&0).copied();
                            let stack_base = if state.use_cont_vars {
                                builder.use_var(state.cont_stack_var)
                            } else {
                                builder.ins().load(
                                    I64,
                                    MemFlagsData::trusted(),
                                    frame_ptr,
                                    CONT_STACK_OFFSET,
                                )
                            };
                            let pushed_cont_len = emit_typed_cont_push(
                                builder,
                                stack_base,
                                site.id,
                                payload,
                                typed_hot_cont_len_value(typed_cont_len),
                                typed_bail_block.expect("typed fused calls must have a bail block"),
                                typed_cont_len_popped,
                            );
                            let target = *state
                                .label_blocks
                                .get(&(inst_id, label.0))
                                .expect("fused call target label must be in this body");
                            let target_fcalls = typed_budget.value(builder);
                            builder.ins().jump(
                                target,
                                &[
                                    BlockArg::from(arg),
                                    BlockArg::from(target_fcalls),
                                    BlockArg::from(pushed_cont_len),
                                ],
                            );
                            builder.switch_to_block(site.block);
                            clear_lattice_values(&mut lattice);
                            lattice.active = true;
                            let params = builder.block_params(site.block);
                            set_lattice_x(&mut lattice, 0, params[0]);
                            set_lattice_y_with_lower(&mut lattice, 0, params[1], payload_lower);
                            typed_budget.set(Some(params[2]));
                            typed_cont_len = Some(params[3]);
                            // params[3] is the length the pop-dispatch carried into
                            // this resume block: the top slot was just read (in
                            // bounds), so the sibling re-descend that reuses it can
                            // skip its capacity check.
                            typed_cont_len_popped = true;
                            block_terminated = false;
                            continue;
                        }
                        emit_cont_push(builder, frame_ptr, site.id, spent_blk);
                        let target = *state
                            .label_blocks
                            .get(&(inst_id, label.0))
                            .expect("fused call target label must be in this body");
                        builder.ins().jump(target, &[]);
                        builder.switch_to_block(site.block);
                        block_terminated = false;
                        continue;
                    }
                    // Native call to the member over the shared frame.
                    let member_ctx = load_local_context(builder, ctx_ptr, member_ctx_ordinal);
                    let fref = jit_module.declare_func_in_func(member_fid, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, member_ctx]);
                    let status = builder.inst_results(call)[0];
                    // Callee unwound (status != OK): spill OUR frame, continuing
                    // past the call when the eventual return threads back through.
                    let prop_blk = builder.create_block();
                    let prop_ip = rec_source_ip_after(rec, idx, source_ips) as i64;
                    let prop_len =
                        y_depth.get(idx + 1).copied().unwrap_or(spent_len as usize) as i64;
                    unwind_blocks.push(PendingUnwindBlock {
                        block: prop_blk,
                        resume_ip: prop_ip,
                        y_len: prop_len,
                        replay_cost: 0,
                        materialization: UnwindMaterialization::Boxed,
                    });
                    let cont_block = builder.create_block();
                    builder.ins().brif(status, prop_blk, &[], cont_block, &[]);
                    builder.seal_block(cont_block);
                    builder.switch_to_block(cont_block);
                    block_terminated = false;
                    continue;
                }
                if let Some(callee) = native_map.get(&label.0) {
                    let callee_ctx = load_local_context(builder, ctx_ptr, callee.context_ordinal);
                    let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                    let status = builder.inst_results(call)[0];
                    let fail = builder.create_block();
                    let cont_block = builder.create_block();
                    // A callee heap shortfall already spilled its own activation.
                    // Add this caller (and any inline ancestors) before returning
                    // UNWIND. Other non-OK statuses retain their whole-region
                    // semantics and propagate unchanged.
                    builder.ins().brif(status, fail, &[], cont_block, &[]);
                    builder.switch_to_block(fail);
                    builder.seal_block(fail);
                    let is_unwind =
                        builder
                            .ins()
                            .icmp_imm(IntCC::Equal, status, i64::from(JITFRAME_UNWIND));
                    let unwind = builder.create_block();
                    let propagate = builder.create_block();
                    builder.ins().brif(is_unwind, unwind, &[], propagate, &[]);
                    builder.switch_to_block(unwind);
                    builder.seal_block(unwind);
                    emit_leaf_unwind_frames(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        InlineUnwindFrame {
                            resume_ip: source_ip_after(source_ips, idx),
                            y_len: process_y_len(y_depth, idx),
                        },
                        inline_unwind,
                    );
                    let unwind_status = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
                    builder.ins().return_(&[unwind_status]);
                    builder.switch_to_block(propagate);
                    builder.seal_block(propagate);
                    builder.ins().return_(&[status]);
                    builder.switch_to_block(cont_block);
                    builder.seal_block(cont_block);
                    block_terminated = false;
                } else {
                    match label_map.get(&label.0).copied() {
                        Some(callee_ir) => {
                            let (s, e) = function_instruction_range(module, callee_ir);
                            let callee_slice = &module.instructions[s..e];
                            // Fresh continuation block (post-call fallthrough) + a
                            // fresh inline-instance id for the callee's blocks.
                            let cont_block = builder.create_block();
                            let callee_id = *next_inst_id;
                            *next_inst_id += 1;
                            let callee_source_ips: Vec<usize> = (s..e).collect();
                            let callee_y_depth = leaf_y_depth(callee_slice)
                                .map_err(|name| JitError::UnsupportedOpcode { name })?;
                            let mut callee_unwind = inline_unwind.to_vec();
                            callee_unwind.push(InlineUnwindFrame {
                                resume_ip: source_ip_after(source_ips, idx),
                                y_len: process_y_len(y_depth, idx),
                            });
                            emit_instrs(
                                builder,
                                state,
                                helper_abi,
                                jit_module,
                                module,
                                label_map,
                                native_map,
                                ext,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                deopt_block,
                                callee_slice,
                                Some(&callee_source_ips),
                                Some(cont_block),
                                callee_id,
                                next_inst_id,
                                bif_scratch_count,
                                self_loop,
                                // Inlining happens only in the leaf / S3a path
                                // (recursion mode admits no inline callees).
                                None,
                                &callee_y_depth,
                                bif_table,
                                // Inherit the region's charging decision: the
                                // spliced callee body is charged per-block iff the
                                // head is (an acyclic region). A self-loop head that
                                // inlines a callee keeps S3b's per-iteration
                                // `iter_cost` (charge off), untouched by #207.
                                charge,
                                false,
                                &callee_unwind,
                            )?;
                            builder.switch_to_block(cont_block);
                            builder.seal_block(cont_block);
                            block_terminated = false;
                        }
                        None => {
                            builder.ins().jump(deopt_block, &[]);
                            block_terminated = true;
                        }
                    }
                }
            }

            // A local tail call (`call_only`). Two lowerings:
            //
            // NATIVE TAIL CALL (target in `native_map`, planned by
            // `plan_tail_targets`): emit a real Cranelift `call` to the target's
            // native entry over the SAME shared `JitFrame` (args already staged in
            // X, register-transparent) and RETURN its status directly. A tail call
            // has no continuation, so every status flows straight to our caller:
            // on OK the callee wrote the tail result to X0 (which IS our return
            // value) and OK propagates; a non-OK status (a Tier-2 deopt, an
            // unguarded raise) propagates to the OUTERMOST `execute_jit`, which
            // re-runs the outermost function from its saved args in the
            // interpreter -- sound because the whole tail tree is pure + acyclic
            // (`plan_tail_targets` / `native_callable`). Same ABI as the non-tail
            // S3d native call; the only difference is unconditional return.
            //
            // S3b SELF-TAIL BACKEDGE (otherwise): the pre-scan admits a `CallOnly`
            // that is the head calling itself with a matching arity and an empty Y
            // frame, so this instruction IS the loop backedge. The tail call has
            // already written the next iteration's args into x[0..arity]; charge
            // the per-iteration reduction cost, yield if the budget is spent, else
            // branch back to the loop header (the head's entry-label block) which
            // re-reads the updated X regs.
            Instruction::CallOnly { label, arity } => {
                if block_terminated {
                    continue;
                }
                // RECURSION MODE member tail-call (Shape-1 / SCC tail cycle).
                // Admission guarantees a `CallOnly` in a recursion member
                // targets a fellow SCC member (the tail-cycle increment: mutual
                // / cyclic TAIL recursion, e.g. `p` tail-calls `q`, `q`
                // tail-calls `p`). The body's per-block charge already billed
                // this activation's taken path -- this `CallOnly` included
                // (`StandardCost::cost(CallOnly) == 1`) -- so here we merely
                // CHECK the budget: spent -> UNWIND at this tail-call ip
                // (`resume_ip = callonly_ip`, `len = 0`: a tail call has an
                // empty live Y frame, so the spill is frame-less); the
                // interpreter re-executes the `call_only`, re-entering the JIT
                // with a fresh burst or yielding. Otherwise native-tail-call the
                // member over the shared frame and RETURN its status directly:
                // a tail call has no continuation, so OK (X0 holds the tail
                // result, which IS this function's result) and a non-OK UNWIND
                // both propagate straight up. The caller has no Y frame
                // (`y_open == 0`, admission-fenced) and no continuation to
                // record, so a callee unwind is FORWARDED without spilling --
                // only the innermost budget-spent site produces a spill record.
                // The burst clamp (`recursive` -> `min(fcalls, BURST)`) bounds
                // the native machine-stack depth: each native tail call charges
                // >= 1, so depth <= burst.
                if let Some(rec) = rec.as_ref() {
                    let (member_fid, member_arity, member_ctx_ordinal) = *rec
                        .members
                        .get(&label.0)
                        .expect("recursion admission admits only SCC-member CallOnly");
                    debug_assert!(
                        *arity == member_arity,
                        "a member tail call's arity must match the member's arity"
                    );
                    let fused_tail = rec.fused_tail_labels.contains(&label.0);
                    let mut fused_jump_values = Vec::new();
                    if fused_tail {
                        let arity = member_arity as usize;
                        fused_jump_values.reserve(arity);
                        for i in 0..arity {
                            if let Some(&v) = lattice.vals.get(&i) {
                                fused_jump_values.push(v);
                            } else {
                                fused_jump_values.push(emit_guarded_x_fixnum_value(
                                    builder,
                                    frame_ptr,
                                    deopt_block,
                                    i,
                                ));
                            }
                        }
                        clear_lattice_x(&mut lattice);
                    } else if lattice.active {
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    }
                    let fc = if fused_tail && raw_tail_budget_state {
                        raw_tail_budget.value(builder)
                    } else {
                        builder
                            .ins()
                            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
                    };
                    let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                    // Budget-spent unwind: spill length 0 (y_open == 0 at a tail
                    // call); resume at the callonly ip so the interp re-executes
                    // the tail call.
                    let spent_blk = builder.create_block();
                    let spent_ip = rec_source_ip(rec, idx, source_ips) as i64;
                    unwind_blocks.push(PendingUnwindBlock {
                        block: spent_blk,
                        resume_ip: spent_ip,
                        y_len: 0,
                        replay_cost: 0,
                        materialization: if fused_tail {
                            for _ in 0..member_arity {
                                builder.append_block_param(spent_blk, I64);
                            }
                            if raw_tail_budget_state {
                                builder.append_block_param(spent_blk, I32);
                            }
                            UnwindMaterialization::RawTailArgs {
                                arity: member_arity as usize,
                                carries_fcalls: raw_tail_budget_state,
                            }
                        } else {
                            UnwindMaterialization::Boxed
                        },
                    });
                    let do_call = builder.create_block();
                    let spent_args = if fused_tail {
                        let mut args = fused_jump_values
                            .iter()
                            .copied()
                            .map(BlockArg::from)
                            .collect::<Vec<_>>();
                        if raw_tail_budget_state {
                            args.push(BlockArg::from(fc));
                        }
                        args
                    } else {
                        Vec::new()
                    };
                    builder
                        .ins()
                        .brif(spent, spent_blk, &spent_args, do_call, &[]);
                    builder.seal_block(do_call);
                    builder.switch_to_block(do_call);
                    if fused_tail {
                        let target = *state
                            .label_blocks
                            .get(&(inst_id, label.0))
                            .expect("fused tail target label must be in this body");
                        let mut target_args: Vec<BlockArg> =
                            fused_jump_values.into_iter().map(BlockArg::from).collect();
                        if raw_tail_budget_state {
                            target_args.push(BlockArg::from(fc));
                        }
                        builder.ins().jump(target, &target_args);
                        block_terminated = true;
                        continue;
                    }
                    let fref = jit_module.declare_func_in_func(member_fid, builder.func);
                    let member_ctx = load_local_context(builder, ctx_ptr, member_ctx_ordinal);
                    if rec.tail_return_calls {
                        // Hidden tail-cycle bodies use Cranelift's `tail`
                        // convention, so this edge can discard the current
                        // machine frame instead of growing one native frame per
                        // member hop.
                        builder.ins().return_call(fref, &[frame_ptr, member_ctx]);
                    } else {
                        // Native tail call to the member over the shared frame;
                        // the callee has written the tail result to X0 on OK, or
                        // returns UNWIND on a propagated unwind. Either way,
                        // return the status directly (no continuation, no
                        // own-frame spill).
                        let call = builder.ins().call(fref, &[frame_ptr, member_ctx]);
                        let status = builder.inst_results(call)[0];
                        builder.ins().return_(&[status]);
                    }
                    block_terminated = true;
                    continue;
                }
                if let Some(callee) = native_map.get(&label.0) {
                    // Flush the lattice before a non-self-tail native tail call
                    // (S3e). The callee reads its args from the X slab, but a
                    // lattice-propagating Move earlier in the body may have left
                    // a stale boxed occupant in the slot the callee reads. (The
                    // self-tail backedge below handles its own flush + PHI-arg
                    // passing, so it is excluded from the catch-all; this path
                    // is the gap.)
                    if lattice.active {
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    }
                    let callee_ctx = load_local_context(builder, ctx_ptr, callee.context_ordinal);
                    let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                    let status = builder.inst_results(call)[0];
                    builder.ins().return_(&[status]);
                    block_terminated = true;
                    continue;
                }
                debug_assert!(
                    inst_id == 0 && label.0 == self_loop.label && *arity == self_loop.arity,
                    "emit_instrs reached a CallOnly that is neither a native tail \
                     target nor the admitted self-tail backedge"
                );
                // S3b self-tail backedge -- CFG-exact reduction accounting. The
                // per-block charge at the top of this loop already decremented
                // `frame.fcalls` for every instruction on THIS iteration's taken
                // path, this `CallOnly` included (`StandardCost::cost(CallOnly) ==
                // 1`), so the budget now reflects the iteration's exact cost (only
                // the taken arm of a branchy body). Here we merely CHECK it: budget
                // spent (`fcalls <= 0`) -> yield; else branch back to the loop
                // header, which re-reads the updated X regs for the next iteration.
                // The backedge's own cost is >= 1, so every iteration makes budget
                // progress (never-starve). No `iter_cost` decrement -- that flat
                // whole-body charge over-billed the un-taken arm each iteration.
                //
                // When the unboxed lattice is active, the backedge ALSO: (a) flushes
                // each accumulator's raw lattice value to the X slab via the
                // inline fixnum store fast path (yield coherence: on a
                // budget-yield the loop state must be live in the boxed X bank
                // for the interpreter resume), and (b) passes the raw values as
                // PHI back-edge args so the next iteration reads them directly
                // (no load + guard + extract). An accumulator not in the lattice
                // (flushed mid-body by a non-lattice op and not re-written) is
                // loaded + guarded from the slab; a non-fixnum (e.g. bignum
                // overflow since the last flush) deopts to the interpreter.
                let header = state.label_blocks[&(0, self_loop.label)];
                let mut backedge_args: Vec<cranelift_codegen::ir::Value> = Vec::new();
                if lattice.active {
                    let arity = self_loop.arity as usize;
                    backedge_args.reserve(arity);
                    for i in 0..arity {
                        if let Some(&v) = lattice.vals.get(&i) {
                            backedge_args.push(v);
                            emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, i);
                        } else {
                            let x_base = builder.ins().load(
                                I64,
                                MemFlagsData::trusted(),
                                frame_ptr,
                                X_REGS_OFFSET,
                            );
                            let word = builder.ins().load(
                                I64,
                                MemFlagsData::trusted(),
                                x_base,
                                (i * 8) as i32,
                            );
                            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
                            let is_fix =
                                builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
                            let ok = builder.create_block();
                            builder.ins().brif(is_fix, ok, &[], deopt_block, &[]);
                            builder.seal_block(ok);
                            builder.switch_to_block(ok);
                            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
                            backedge_args.push(val);
                        }
                    }
                    clear_lattice_x(&mut lattice);
                }
                let fc = builder
                    .ins()
                    .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
                let zero32 = builder.ins().iconst(I32, 0);
                let spent = builder.ins().icmp(IntCC::SignedLessThanOrEqual, fc, zero32);
                let allowed = builder.ins().load(
                    I32,
                    MemFlagsData::trusted(),
                    frame_ptr,
                    NATIVE_YIELD_ALLOWED_OFFSET,
                );
                let allowed = builder.ins().icmp_imm(IntCC::NotEqual, allowed, 0);
                let should_yield = builder.ins().band(spent, allowed);
                let backedge_block_args: Vec<BlockArg> =
                    backedge_args.iter().map(|&v| v.into()).collect();
                builder.ins().brif(
                    should_yield,
                    self_loop.yield_block,
                    &[],
                    header,
                    &backedge_block_args,
                );
                block_terminated = true;
            }

            // `call_ext {arity, dest}` -- a non-tail CROSS-MODULE call (P1/P2).
            //
            // `dest` resolves through its persistent dispatch slot in `ext.slots`
            // (every plain ext target gets one; a not-yet-compiled callee routes
            // through the interpreter trampoline). Two stages of codegen:
            //
            //   1. EPOCH GUARD (P1): the caller BAKES the callee's SLOT ADDRESS
            //      into its machine code, so a hot code reload between compile and
            //      call would make its contents STALE. Inline an `atomic_load` of
            //      the global `code_load_epoch` (SeqCst, see `emit_ext_epoch_guard`)
            //      and compare to the compile-time snapshot `ext.epoch0`; if it
            //      MOVED, DEOPT -- the interpreter re-run re-resolves `dest` through
            //      the live `module_table` (OTP late-binding), so a reload is NEVER
            //      served a stale native entry. The load pairs with the reload's
            //      Release bump: observing the new epoch implies the new code is
            //      visible. This closes the concurrent mid-flight reload window the
            //      whole-cache P0 clear cannot (P0 only fires at the next hook entry).
            //
            //   2. SLOT CALL (P2): load the slot's entry word and `call_indirect`
            //      over the SHARED `frame_ptr`/`ctx_ptr` (args already staged in
            //      x[0..arity], register-transparent). A non-OK status PROPAGATES
            //      up (`return_(status)`) to the outermost `execute_jit`, which --
            //      because this function has ext calls -- RE-RUNS the whole region
            //      in the interpreter WITH the process's `module_table` (the
            //      `has_ext_calls` reinterpret path), sound because the region is
            //      pure. A heap UNWIND is first translated to DEOPT because its
            //      resume IP belongs to the callee module.
            Instruction::CallExt { arity: _, dest } => {
                if block_terminated {
                    continue;
                }
                // W3b: a never-returning erlang:error/1 / nif_error/1 call-out can
                // only raise. Jump to the deopt/unwind block (no lattice flush --
                // same convention as the fixnum-guard-miss deopt): the interpreter
                // re-runs the faulting op and raises the exact OTP exception. The
                // block is terminated (the call never returns).
                if is_never_returning_error_call(instr) {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                }
                if is_static_append_call_ext(instr) {
                    flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let ret = call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::AppendCallExt,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        zero,
                        zero
                    );
                    let cont_block = builder.create_block();
                    builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
                    builder.switch_to_block(cont_block);
                    builder.seal_block(cont_block);
                    block_terminated = false;
                    continue;
                }
                let key = dispatch_key(&dest.module, &dest.function, dest.arity);
                if let Some(raw) = ext.raw_fixnum.get(&key).copied() {
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    if charge {
                        charge_reductions(builder, frame_ptr, raw.reduction_cost);
                    }
                    emit_fixnum_arith(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        raw.op,
                        &FixnumOperand::XReg(raw.a_x),
                        &FixnumOperand::XReg(raw.b_x),
                        raw.dst_x,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                let call = if let Some(ordinal) = ext.slot_ordinal(&key) {
                    // SLOT DISPATCH: atomically load one pointer to the callee's
                    // immutable NativeTarget, then load BOTH its entry and exact
                    // code context. The target is either a compiled native pair
                    // or the interpreter-trampoline pair (which returns
                    // JITFRAME_DEOPT). The epoch guard stays per-site: it bounds
                    // a reload's observation window, and sync/clear keeps slot
                    // contents at the caller's generation whenever it passes.
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    let sig_ref = builder.import_signature(main_sig(jit_module, None));
                    let slot_addr = emit_ext_slot_addr(builder, ctx_ptr, ordinal);
                    let target_addr = builder
                        .ins()
                        .iadd_imm(slot_addr, i64::from(DISPATCH_SLOT_TARGET_OFFSET));
                    let target =
                        builder
                            .ins()
                            .atomic_load(I64, MemFlagsData::trusted(), target_addr);
                    let entry = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_ENTRY_OFFSET,
                    );
                    let callee_ctx = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_CODE_CTX_OFFSET,
                    );
                    builder
                        .ins()
                        .call_indirect(sig_ref, entry, &[frame_ptr, callee_ctx])
                } else {
                    // Admission guarantees membership; the `None` arm is defensive.
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let status = builder.inst_results(call)[0];
                emit_ext_unwind_deopt_guard(builder, status);
                let fail = builder.create_block();
                let cont_block = builder.create_block();
                builder.ins().brif(status, fail, &[], cont_block, &[]);
                builder.switch_to_block(fail);
                builder.seal_block(fail);
                builder.ins().return_(&[status]);
                builder.switch_to_block(cont_block);
                builder.seal_block(cont_block);
                block_terminated = false;
            }

            // `call_ext_only {arity, dest}` -- a CROSS-MODULE TAIL call (P1/P2).
            // Same epoch guard + shared-frame native call as `CallExt`, but a tail
            // call has no continuation: the callee has already written the tail
            // result to X0 (== our return value), so its status is returned
            // DIRECTLY (OK propagates the result; a non-OK deopt/exception
            // propagates to the outermost interpreter re-run). As above, a heap
            // UNWIND becomes DEOPT before it crosses the module boundary.
            Instruction::CallExtOnly { arity: _, dest } => {
                if block_terminated {
                    continue;
                }
                // W3b: a never-returning erlang:error/1 / nif_error/1 tail call-out
                // -- jump to the deopt/unwind block (interpreter re-runs + raises).
                if is_never_returning_error_call(instr) {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                }
                let key = dispatch_key(&dest.module, &dest.function, dest.arity);
                let call = if let Some(ordinal) = ext.slot_ordinal(&key) {
                    // SLOT DISPATCH (tail form) -- see the `CallExt` arm.
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    let sig_ref = builder.import_signature(main_sig(jit_module, None));
                    let slot_addr = emit_ext_slot_addr(builder, ctx_ptr, ordinal);
                    let target_addr = builder
                        .ins()
                        .iadd_imm(slot_addr, i64::from(DISPATCH_SLOT_TARGET_OFFSET));
                    let target =
                        builder
                            .ins()
                            .atomic_load(I64, MemFlagsData::trusted(), target_addr);
                    let entry = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_ENTRY_OFFSET,
                    );
                    let callee_ctx = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_CODE_CTX_OFFSET,
                    );
                    builder
                        .ins()
                        .call_indirect(sig_ref, entry, &[frame_ptr, callee_ctx])
                } else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let status = builder.inst_results(call)[0];
                emit_ext_unwind_deopt_guard(builder, status);
                builder.ins().return_(&[status]);
                block_terminated = true;
            }

            // All unsupported opcodes were caught in the pre-scan.
            _ => {}
        }
    }

    // Fallthrough at end of function. Leaf mode deopts (re-run). Recursion mode
    // takes a defensive `JITFRAME_BAIL` -- a well-formed function always leaves
    // via `Return` / unwind, so this is reached only if the static analysis was
    // wrong; the hook then marks the function interpreter_only (breaking any
    // re-entry) and re-runs from the saved args.
    if !block_terminated {
        if rec.is_some() {
            let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
            builder.ins().return_(&[bv]);
        } else if process_mode {
            let idx = instrs.len().saturating_sub(1);
            let exit =
                process_exit_block(builder, &mut process_exit_blocks, source_ips, y_depth, idx);
            builder.ins().jump(exit, &[]);
        } else {
            builder.ins().jump(deopt_block, &[]);
        }
    }

    if let Some(return_block) = fused_return_block {
        builder.switch_to_block(return_block);
        if typed_hot_state {
            let params = builder.block_params(return_block);
            let return_value = params[0];
            let fcalls = params[1];
            let cont_len = params[2];
            let stack_base = if state.use_cont_vars {
                builder.use_var(state.cont_stack_var)
            } else {
                builder
                    .ins()
                    .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET)
            };
            emit_typed_cont_pop_dispatch(
                builder,
                helper_abi,
                frame_ptr,
                stack_base,
                ctx_ptr,
                zero,
                &continuation_dispatch,
                return_value,
                fcalls,
                cont_len,
            );
        } else {
            emit_cont_pop_dispatch(builder, frame_ptr, &continuation_dispatch);
        }
    }

    let fused_drain_block = rec
        .as_ref()
        .is_some_and(|r| !r.fused_call_labels.is_empty())
        .then(|| builder.create_block());
    let fused_unwind_block = fused_drain_block.map(|_| {
        let block = builder.create_block();
        builder.append_block_param(block, I64);
        builder.append_block_param(block, I64);
        block
    });

    // Recursion mode: fill every per-instruction / self-call unwind block. In
    // ordinary recursion each block spills the current activation directly. In
    // fused non-tail recursion, many sites need the same spill-plus-continuation
    // drain sequence; route them through one shared cold block so the generated
    // hot body does not carry a duplicate drain loop at every miss edge.
    if let Some(tb) = typed_bail_block {
        builder.switch_to_block(tb);
        let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
        builder.ins().return_(&[bv]);
    }

    for pending in native_yield_blocks {
        builder.switch_to_block(pending.block);
        let params = builder.block_params(pending.block);
        let x0 = params[0];
        let y0 = (pending.y_len > 0).then_some(params[1]);
        let fcalls = params[1 + usize::from(pending.y_len > 0)];
        let cont_len = params[2 + usize::from(pending.y_len > 0)];
        let allowed = builder.ins().load(
            I32,
            MemFlagsData::trusted(),
            frame_ptr,
            NATIVE_YIELD_ALLOWED_OFFSET,
        );
        let allowed = builder.ins().icmp_imm(IntCC::NotEqual, allowed, 0);
        let do_native = builder.create_block();
        let mut fallback_args = vec![BlockArg::from(x0)];
        if let Some(y0) = y0 {
            fallback_args.push(BlockArg::from(y0));
        }
        fallback_args.push(BlockArg::from(fcalls));
        fallback_args.push(BlockArg::from(cont_len));
        builder.ins().brif(
            allowed,
            do_native,
            &[],
            pending.fallback_block,
            &fallback_args,
        );

        builder.switch_to_block(do_native);
        builder.seal_block(do_native);
        emit_native_recursion_yield_return(
            builder,
            frame_ptr,
            pending.target_label,
            pending.cont_id,
            pending.resume_ip,
            pending.y_len,
            x0,
            y0,
            fcalls,
            cont_len,
        );
    }

    for pending in unwind_blocks {
        builder.switch_to_block(pending.block);
        if pending.replay_cost != 0 {
            let fcalls = builder
                .ins()
                .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
            let fcalls = builder
                .ins()
                .iadd_imm(fcalls, i64::from(pending.replay_cost));
            emit_store_fcalls(builder, frame_ptr, fcalls);
        }
        match pending.materialization {
            UnwindMaterialization::Boxed => {}
            UnwindMaterialization::RawTailArgs {
                arity,
                carries_fcalls,
            } => {
                let params = builder.block_params(pending.block).to_vec();
                if carries_fcalls {
                    let fcalls = params[arity];
                    emit_store_fcalls(builder, frame_ptr, fcalls);
                }
                if arity <= 2 && fused_unwind_block.is_none() {
                    let raw0 = params.first().copied().unwrap_or(zero);
                    let raw1 = if arity > 1 { params[1] } else { zero };
                    let packed = builder
                        .ins()
                        .iconst(I64, pack_resume_and_len(pending.resume_ip, arity as i64));
                    let status = call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::RawTailUnwind,
                        frame_ptr,
                        ctx_ptr,
                        raw0,
                        raw1,
                        packed
                    );
                    builder.ins().return_(&[status]);
                    continue;
                }
                for (idx, raw) in params.into_iter().take(arity).enumerate() {
                    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, raw, idx);
                }
            }
            UnwindMaterialization::TypedCurrent => {
                let params = builder.block_params(pending.block);
                let x0 = params[0];
                let y0 = (pending.y_len > 0).then_some(params[1]);
                let fcalls = params[1 + usize::from(pending.y_len > 0)];
                let cont_len = params[2 + usize::from(pending.y_len > 0)];
                emit_store_fcalls(builder, frame_ptr, fcalls);
                emit_store_typed_cont_len(builder, frame_ptr, cont_len);
                if let Some(drain) = fused_drain_block {
                    let y0 = y0.unwrap_or(zero);
                    let packed = builder
                        .ins()
                        .iconst(I64, pack_resume_and_len(pending.resume_ip, pending.y_len));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::TypedCurrentSpill,
                        frame_ptr,
                        ctx_ptr,
                        x0,
                        y0,
                        packed
                    );
                    builder.ins().jump(drain, &[]);
                    continue;
                }
                emit_materialize_typed_current_frame(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    x0,
                    y0,
                    pending.y_len,
                );
            }
        }
        let rip = builder.ins().iconst(I64, pending.resume_ip);
        let lenv = builder.ins().iconst(I64, pending.y_len);
        if let Some(shared) = fused_unwind_block {
            builder
                .ins()
                .jump(shared, &[BlockArg::from(rip), BlockArg::from(lenv)]);
            continue;
        }
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            lenv,
            zero
        );
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
    }

    if let Some(shared) = fused_unwind_block {
        builder.switch_to_block(shared);
        let params = builder.block_params(shared);
        let rip = params[0];
        let lenv = params[1];
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            lenv,
            zero
        );
        let drain = fused_drain_block.expect("fused unwind block requires a drain block");
        builder.ins().jump(drain, &[]);
    }

    if let Some(drain) = fused_drain_block {
        builder.switch_to_block(drain);
        if typed_hot_state {
            emit_typed_unwind_continuation_drain(
                builder,
                helper_abi,
                frame_ptr,
                ctx_ptr,
                zero,
                &continuation_dispatch,
            );
        } else {
            emit_unwind_continuation_drain(
                builder,
                helper_abi,
                frame_ptr,
                ctx_ptr,
                zero,
                &continuation_dispatch,
            );
        }
    }

    for pending in process_exit_blocks {
        builder.switch_to_block(pending.block);
        let packed = builder
            .ins()
            .iconst(I64, pack_resume_and_len(pending.resume_ip, pending.y_len));
        let shim = match pending.step {
            ProcessExitStep::Continue => NativeHelper::ProcessExitContinue,
            ProcessExitStep::Wait => NativeHelper::ProcessExitWait,
        };
        let status = call_helper!(
            builder, helper_abi, shim, frame_ptr, ctx_ptr, packed, zero, zero
        );
        builder.ins().return_(&[status]);
    }

    Ok(())
}

/// Whole-region S3a inline predicate. Walks `slice` (a head or callee body) and
/// returns `Ok(())` iff every op is either JIT-able at Tier 1 or a local `Call`
/// whose callee is itself inlinable (recursively). A callee is inlinable when it
/// (a) resolves to a local `FunctionIr`, (b) is not already on the inline stack
/// (cycle guard -- self/mutual recursion never inlines), and (c) keeps the
/// running total inlined IR-instruction count under `budget`. Any failure
/// rejects the WHOLE region (the head stays interpreter-only -- no partial
/// regions in S3a). `CallExt` and every other unsupported op are rejected via
/// `unsupported_name`, so cross-module calls defer to a later sub-chunk.
/// See `docs/perf/experiments/jit-s3-inter-function-inlining.md`.
///
/// `CallOnly` (a local tail call) handling has three cases, in order:
///  1. The self-tail loop backedge (head calling itself, empty Y) -- accepted;
///     `emit_instrs` lowers it as a native reduction-yielding loop (S3b).
///  2. A `native`-set member -- the caller PLANNED this tail target as a native
///     JIT->JIT tail call (`plan_tail_targets`), so `emit_instrs` lowers it to a
///     native call whose status is returned directly. Accepted here without
///     recursing (the target is compiled as its own function).
///  3. `tailcall_recurse == true` (the `native_callable` transitive-validation
///     context only) -- recurse into the tail target's body with the cycle guard
///     to prove it is pure + JIT-able + ACYCLIC, exactly as a non-tail `Call` is
///     validated. This is what lets a tail-call CHAIN (`f` tail-calls `g`, `g`
///     tail-calls `h`) form: each link is validated transitively. The cycle
///     guard rejects mutual/self tail recursion (would native-recurse unbounded
///     and never yield), so those stay on the deopt path.
///
/// Otherwise the tail call is rejected (`Err("CallOnly")`) and the whole region
/// stays interpreter-only.
#[allow(clippy::too_many_arguments)]
fn region_inlinable(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    inline_stack: &mut Vec<(AtomIndex, u32)>,
    budget: &mut usize,
    native: &HashSet<u32>,
    tailcall_recurse: bool,
    ext_caller: bool,
    bif_table: &BifTable,
) -> Result<(), &'static str> {
    // Running Y-stack depth (Allocate/Deallocate balance) in THIS instance's
    // linear scan. Used only to prove the Y-stack is empty at a self-tail backedge
    // (S3b): the region-local scratch Y is not preserved across a yield.
    let mut y_open: usize = 0;
    for instr in slice {
        if let Instruction::Call { label, .. } = instr {
            // S3d: a `native`-marked callee is reached by a native JIT->JIT call,
            // NOT inlined -- it is a separate compiled function (validated + built
            // by `compile_function`), so it is a leaf w.r.t. THIS function's
            // inline tree: do not recurse into it and do not charge the budget.
            if native.contains(&label.0) {
                continue;
            }
            let callee = label_map
                .get(&label.0)
                .copied()
                .ok_or("Call-unresolved-callee")?;
            if inline_stack
                .iter()
                .any(|(n, a)| *n == callee.name && *a == callee.arity)
            {
                return Err("Call-recursive-inline");
            }
            let (s, e) = function_instruction_range(module, callee);
            let callee_slice = &module.instructions[s..e];
            if callee_slice.len() > *budget {
                return Err("Call-inline-budget");
            }
            *budget -= callee_slice.len();
            inline_stack.push((callee.name.clone(), callee.arity));
            let res = region_inlinable(
                module,
                label_map,
                callee_slice,
                inline_stack,
                budget,
                native,
                tailcall_recurse,
                ext_caller,
                bif_table,
            );
            inline_stack.pop();
            res?;
        } else if let Instruction::CallOnly { label, arity } = instr {
            // S3b: a tail call to THIS head function is a native LOOP backedge, not
            // a recursive inline. Accept only at the head level (inline depth 1),
            // for a matching target + arity, and only when the Y-stack is provably
            // empty here (no open frame) -- the region-local scratch Y is not
            // preserved across a yield, so a loop-carried Y frame would be lost.
            //
            // NON-CASE (verified by BEAM disassembly): `y_open != 0` at a self-tail
            // `CallOnly` cannot occur in valid BEAM. A tail call ALWAYS cleans its
            // frame -- either there is none (`call_only`, e.g. a pure X-register
            // accumulator loop) or `call_last N Label Dealloc` deallocates the frame
            // and THEN tail-calls, which DREAM lowers to `Deallocate(N) + CallOnly`,
            // driving `y_open` back to 0 before this point (the `Deallocate` arm
            // below). So a genuine Y-frame loop (`allocate` ... `call helper` ...
            // `call_last`) passes too. A live frame at a tail call would leak, which
            // the BEAM compiler never emits. The fence is therefore defensive and is
            // never observed to reject a real self-tail loop; a "loop-carried Y"
            // increment would only matter for backward-`Jump` loops (a live frame
            // across a within-function back-edge), which the JIT rejects wholesale
            // via the unsupported-`Jump` check -- a separate, larger feature.
            let is_self_tail = inline_stack.len() == 1
                && *arity == inline_stack[0].1
                && label_map
                    .get(&label.0)
                    .is_some_and(|c| c.name == inline_stack[0].0 && c.arity == inline_stack[0].1)
                && y_open == 0;
            if is_self_tail {
                // The self-tail backedge; `emit_instrs` lowers it (S3b loop).
            } else if native.contains(&label.0) {
                // A PLANNED native tail-call target (`plan_tail_targets`): it is
                // compiled as its own function; `emit_instrs` lowers this
                // `CallOnly` to a native call whose status is returned directly.
                // Do not recurse (the target's tree was validated at plan time).
            } else if tailcall_recurse {
                // `native_callable` transitive validation: prove the tail target
                // is pure + JIT-able + acyclic by recursing, exactly like a
                // non-tail `Call`. The cycle guard rejects mutual/self tail
                // recursion (unbounded native recursion, no reduction yield).
                let callee = label_map
                    .get(&label.0)
                    .copied()
                    .ok_or("CallOnly-unresolved-callee")?;
                if callee.arity != *arity {
                    return Err("CallOnly-arity-mismatch");
                }
                if inline_stack
                    .iter()
                    .any(|(n, a)| *n == callee.name && *a == callee.arity)
                {
                    return Err("CallOnly-recursive-tail");
                }
                let (s, e) = function_instruction_range(module, callee);
                let callee_slice = &module.instructions[s..e];
                inline_stack.push((callee.name.clone(), callee.arity));
                let res = region_inlinable(
                    module,
                    label_map,
                    callee_slice,
                    inline_stack,
                    budget,
                    native,
                    tailcall_recurse,
                    ext_caller,
                    bif_table,
                );
                inline_stack.pop();
                res?;
            } else {
                return Err("CallOnly");
            }
        } else if is_static_append_call_ext(instr) {
            // Static `erlang:++/2` is a BIF call_ext shape, not a user-module
            // cross-module call. The emitter lowers it through the dedicated
            // append shim and deopts on error to preserve canonical CallExt
            // exception frames.
        } else if matches!(
            instr,
            Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
        ) {
            // A cross-module call. In EXT-CALLER mode a HEAD-LEVEL cross-module
            // `CallExt`/`CallExtOnly` is lowered via the epoch-guarded ext path
            // (its target was resolved by `plan_ext_caller` to a dispatch slot in
            // `ext.slots`), so here it is a leaf boundary: not inlined, not
            // charged. This is what admits a head that MIXES a same-module
            // `Call`/`CallOnly` with a cross-module call. Deeper in an inlined
            // callee's tree (`inline_stack.len() > 1`) there is NO ext context for
            // the nested target, so it rejects -- keeping the mixed scope to
            // head-level ext + ext-FREE local trees (nested ext stays on deopt).
            // Outside ext-caller mode every cross-module call rejects (today's
            // behaviour), routed through `unsupported_name` for the exact name.
            if !(ext_caller && inline_stack.len() == 1) {
                return Err(unsupported_name(instr, bif_table).unwrap_or("CallExt"));
            }
        } else if let Instruction::Allocate { stack_need, .. }
        | Instruction::AllocateHeap { stack_need, .. } = instr
        {
            y_open += *stack_need as usize;
        } else if let Instruction::Deallocate { n } = instr {
            y_open = y_open.saturating_sub(*n as usize);
        } else if let Some(name) = unsupported_name(instr, bif_table) {
            return Err(name);
        }
    }
    Ok(())
}

/// The S3d native-call plan for one function's compiled body: the set of callee
/// entry labels reached by a native JIT->JIT call rather than inlined. v1 policy
/// (kept deliberately simple -- the bench drives any refinement): native-call a
/// local callee iff it is called >=2 times in this function's OWN slice (the
/// caller-fold: pay the seam entry once, then cheap native calls). All other
/// calls follow the S3a inline path. A native target must additionally be
/// native-callable (pure + acyclic transitively -- checked by
/// [`native_callable`]); if a >=2-call callee is NOT native-callable the whole
/// region does not form. Returns `Err` if a native target is impure/recursive.
fn plan_native_targets(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    self_mfa: (&AtomIndex, u32),
    policy: NativeLoweringPolicy,
    bif_table: &BifTable,
) -> Result<HashSet<u32>, &'static str> {
    // Budget-bump A/B baseline: force every callee onto the S3a inline path so
    // the lab can measure inline-N-copies vs the native call on the same module.
    if policy.force_inline_only {
        return Ok(HashSet::new());
    }
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for instr in slice {
        if let Instruction::Call { label, .. } = instr {
            *counts.entry(label.0).or_insert(0) += 1;
        }
    }
    let mut native: HashSet<u32> = HashSet::new();
    for (label_n, count) in counts {
        if count < 2 {
            continue;
        }
        let callee = label_map
            .get(&label_n)
            .copied()
            .ok_or("Call-unresolved-callee")?;
        // A native target must be pure + acyclic transitively (the ratified
        // soundness invariant for re-run-from-outermost). The self mfa seeds the
        // cycle guard so a callee that reaches back to THIS function is rejected.
        native_callable(module, label_map, callee, self_mfa, bif_table)?;
        native.insert(label_n);
    }
    Ok(native)
}

/// The native TAIL-call plan for one function's compiled body: the set of local
/// `CallOnly` target labels that lower to a native JIT->JIT tail call (a `call`
/// to the target's native entry whose status is returned directly) rather than
/// deopting the whole function to the interpreter.
///
/// A `CallOnly` target is admitted iff it is (a) a resolvable local function of
/// matching arity, (b) NOT the function itself (a self tail call is the S3b loop
/// backedge, lowered separately -- never a native tail call), and (c)
/// native-callable: pure + JIT-able + ACYCLIC over the whole transitive
/// `Call`/`CallOnly` tree (`native_callable`, which now recurses tail edges).
/// Acyclicity is the load-bearing fairness/soundness guard: a tail-call cycle
/// (mutual or self tail recursion) would native-recurse unbounded and never
/// charge/yield reductions, so it is rejected and stays on the deopt path -- as
/// does a target whose tree reaches an unsupported/impure op or a non-tail
/// recursion SCC. A non-admitted `CallOnly` is simply left out of the set; the
/// caller's `region_inlinable` pre-scan then rejects it, keeping the whole
/// function interpreter-only (the correct fallback).
///
/// Soundness of the direct return: the whole transitive tree is pure, so a
/// callee status other than OK (a Tier-2 deopt, an unguarded raise) propagates
/// to the OUTERMOST `execute_jit`, which re-runs the outermost function from its
/// saved args in the interpreter -- reproducing the exact result/exception. On
/// OK the callee has already written the tail result to X0, which is exactly the
/// caller's own return value, so returning the callee's OK status is correct.
fn plan_tail_targets(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    self_mfa: (&AtomIndex, u32),
    self_entry: u32,
    policy: NativeLoweringPolicy,
    bif_table: &BifTable,
) -> HashSet<u32> {
    // Budget-bump A/B baseline parity: when the lab forces max-inline, a general
    // tail call has no continuation to inline into, so there is nothing to force
    // -- but honour the knob by planning no native tail calls (the function then
    // deopts, matching the pre-tail-call baseline).
    if policy.force_inline_only {
        return HashSet::new();
    }
    let mut tails: HashSet<u32> = HashSet::new();
    for instr in slice {
        if let Instruction::CallOnly { label, arity } = instr {
            // Self tail call -> S3b loop backedge, handled by `is_self_tail`.
            if label.0 == self_entry {
                continue;
            }
            let Some(callee) = label_map.get(&label.0).copied() else {
                continue;
            };
            if callee.arity != *arity {
                continue;
            }
            if native_callable(module, label_map, callee, self_mfa, bif_table).is_ok() {
                tails.insert(label.0);
            }
        }
    }
    tails
}

/// True (`Ok`) iff `callee` and its whole transitive callee tree are pure +
/// JIT-able + acyclic -- the requirement for a native JIT->JIT call target. Uses
/// [`region_inlinable`] with an UNBOUNDED budget (a native callee may be any
/// size) and no nested native set: the check only cares that the tree is
/// JIT-compilable at all (the callee's own compile decides inline-vs-native for
/// its sub-callees). `ancestor` seeds the cycle guard so mutual native recursion
/// (A native-calls B, B native-calls A) is rejected.
fn native_callable(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    callee: &FunctionIr,
    ancestor: (&AtomIndex, u32),
    bif_table: &BifTable,
) -> Result<(), &'static str> {
    let (s, e) = function_instruction_range(module, callee);
    let callee_slice = &module.instructions[s..e];
    let mut stack = vec![
        (ancestor.0.clone(), ancestor.1),
        (callee.name.clone(), callee.arity),
    ];
    let mut budget = usize::MAX;
    let empty = HashSet::new();
    // `tailcall_recurse = true`: a native-call target's transitive tree may
    // contain local tail calls (`CallOnly`); validate them by recursion with the
    // cycle guard so a tail-call CHAIN is admissible and a tail cycle is rejected.
    // `ext_caller = false`: a native-call target's tree must be ext-FREE (a nested
    // cross-module call has no ext context over a foreign frame), so a `CallExt`
    // anywhere in the tree rejects it as a native target -- keeping the mixed
    // admission scoped to head-level ext calls only.
    region_inlinable(
        module,
        label_map,
        callee_slice,
        &mut stack,
        &mut budget,
        &empty,
        true,
        false,
        bif_table,
    )
}

// ---------------------------------------------------------------------------
// Cross-module CallExt caller admission (P1/P2)
// ---------------------------------------------------------------------------

/// True iff `instr` is a native-record opcode whose shim reads
/// `JitFrame.module` (or, conservatively, any native-record op). Such an op is
/// module-dependent, so a function containing one is NOT safe to native-call
/// over a foreign caller's shared frame (the record would resolve against the
/// CALLER's module). Excludes the whole family for robustness.
fn is_native_record_op(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::PutRecord { .. }
    )
}

/// The outcome of admitting a HEAD as a cross-module `CallExt` caller (P1/P2).
enum ExtPlan {
    /// Native-lowerable now: the epoch-guarded slot-dispatch context.
    Admitted(ExtCallCtx),
    /// The EXT leg is structurally impossible to native-lower (an unsupported op
    /// on the leaf surface). Fall through to the shipped deopt path. (A local
    /// same-module call is NOT a reject: it is handled by the mixed-head
    /// local-call planner.)
    Reject,
}

/// Admit a HEAD as a cross-module `CallExt` caller (P1/P2).
///
/// This validates only the CROSS-MODULE (ext) leg. A local same-module
/// `Call`/`CallOnly` is IGNORED here (a mixed head is admitted -- the local leg
/// is planned + native-lowered by the caller's `plan_local_natives`).
///
/// [`ExtPlan::Admitted`] iff every instruction is (a) a supported leaf op
/// (`unsupported_name == None`), (b) a local same-module `Call`/`CallOnly`
/// (handled by the local-call planner), or (c) a `CallExt`/`CallExtOnly`. EVERY
/// plain ext target resolves through its persistent dispatch slot (created here
/// if this is the first reference), so callee compile state never defers or
/// rejects the caller: an already-compiled `ext_callable` callee is seeded into
/// its slot; anything else routes through the interpreter trampoline at runtime.
///
/// [`ExtPlan::Reject`] only on an unsupported leaf op. `epoch0` is snapshotted
/// from the live `code_load_epoch` (the value the hook synced its cache to
/// before this compile), so the emitted guard deopts on any code load after
/// compile time.
fn plan_ext_caller(
    instrs: &[Instruction],
    ext_view: &ExtView,
    bif_table: &BifTable,
    code_load_epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
    dispatch: &mut DispatchTable,
) -> ExtPlan {
    let mut raw_fixnum: HashMap<DispatchKey, ExtRawFixnumOp> = HashMap::new();
    let mut slots: HashMap<DispatchKey, Arc<DispatchSlot>> = HashMap::new();
    let mut slot_order = Vec::new();
    let generation = code_load_epoch.load();
    for instr in instrs {
        match instr {
            instr if is_static_append_call_ext(instr) => {}
            // A never-returning erlang:error/1 / nif_error/1 call-out lowers to
            // an unconditional deopt jump (W3b) -- it needs no resolution here.
            instr if is_never_returning_error_call(instr) => {}
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                let key = dispatch_key(&dest.module, &dest.function, dest.arity);
                // Every plain ext target resolves through its persistent
                // dispatch slot -- admission no longer depends on the callee's
                // compile state (an uncompiled or non-ext_callable callee routes
                // through the interpreter trampoline at runtime). An
                // already-compiled ext_callable callee is seeded into the slot
                // now, and its raw-fixnum density fast path (CallExt only) is
                // kept when available.
                if let Some(target) = ext_view.get(&key)
                    && target.ext_callable
                {
                    if let Some(raw) = target.raw_fixnum {
                        raw_fixnum.insert(key.clone(), raw);
                    }
                    if !target.code_ptr.is_null() {
                        dispatch.install(&key, target.code_ptr, generation);
                    }
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = slots.entry(key) {
                    let slot = dispatch.slot(entry.key(), generation);
                    slot_order.push(entry.key().clone());
                    entry.insert(slot);
                }
            }
            // A local same-module `Call`/`CallOnly` is NOT rejected here: the
            // mixed-head admission (the caller's `plan_local_natives`) handles it
            // through the normal same-module lowering (inline / native call /
            // native tail call over the shared frame). `plan_ext_caller` only
            // validates the cross-module (ext) leg; the local leg is validated
            // separately. A local call whose tree cannot be native-lowered
            // (recursive / impure / a callee that itself makes a cross-module
            // call) makes `plan_local_natives` fail, which keeps the head on the
            // deopt path -- so ignoring it here is safe.
            Instruction::Call { .. } | Instruction::CallOnly { .. } => {}
            other => {
                if unsupported_name(other, bif_table).is_some() {
                    return ExtPlan::Reject;
                }
            }
        }
    }
    ExtPlan::Admitted(ExtCallCtx {
        raw_fixnum,
        slots,
        slot_order,
        epoch0: generation,
        epoch_owner: Arc::clone(code_load_epoch),
    })
}

fn raw_ext_fixnum_for_instr<'a>(
    ext: &'a ExtCallCtx,
    instr: &Instruction,
) -> Option<&'a ExtRawFixnumOp> {
    let Instruction::CallExt { dest, .. } = instr else {
        return None;
    };
    let key = dispatch_key(&dest.module, &dest.function, dest.arity);
    ext.raw_fixnum.get(&key)
}

/// True iff `func_ir` and its whole transitive SAME-MODULE `Call`/`CallOnly`
/// tree are MODULE-AGNOSTIC: no native-record opcode (which reads
/// `JitFrame.module`) and no cross-module `CallExt`/`CallExtOnly`. A
/// module-agnostic function runs correctly over ANY caller's shared frame -- the
/// P2 requirement for being a native cross-module `CallExt` target (combined with
/// non-recursive + no ext calls, checked by the caller). A cycle in the tree
/// short-circuits to `true` for that edge: a recursive function is never
/// `ext_callable` anyway (its `recursive` flag gates it), so the walk only needs
/// to terminate.
fn region_module_agnostic(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let mut stack: Vec<(AtomIndex, u32)> = Vec::new();
    module_agnostic_walk(module, &label_map, func_ir, &mut stack)
}

fn module_agnostic_walk(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    func_ir: &FunctionIr,
    stack: &mut Vec<(AtomIndex, u32)>,
) -> bool {
    if stack
        .iter()
        .any(|(n, a)| *n == func_ir.name && *a == func_ir.arity)
    {
        return true; // cycle edge: terminate (recursive => not ext_callable regardless)
    }
    stack.push((func_ir.name.clone(), func_ir.arity));
    let (s, e) = function_instruction_range(module, func_ir);
    let mut ok = true;
    for instr in &module.instructions[s..e] {
        if is_native_record_op(instr)
            || (!is_static_append_call_ext(instr)
                && matches!(
                    instr,
                    Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                ))
        {
            ok = false;
            break;
        }
        if let Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } = instr
            && let Some(callee) = label_map.get(&label.0).copied()
            && !module_agnostic_walk(module, label_map, callee, stack)
        {
            ok = false;
            break;
        }
    }
    stack.pop();
    ok
}

// ---------------------------------------------------------------------------
// Recursion mode (Shape-1 non-tail self-recursion) admission
// ---------------------------------------------------------------------------

/// A validated member of a recursion SCC: its IR plus the per-instruction
/// Y-depth (spill lengths) that recursion admission produced for it.
struct SccMember {
    func_ir: FunctionIr,
    y_depth: Vec<usize>,
    cache_guarded_x_operands: bool,
}

/// Maximum SCC size admitted to recursion mode. Real mutual recursion is 2-3
/// functions; a giant SCC (unlikely, and expensive to batch-compile) stays
/// interpreted.
const RECURSION_SCC_MAX: usize = 8;

/// Recursion-mode admission, unified across increment 1 (self-recursion),
/// increment 2 (mutual recursion), and tail-call cycles (mutual/cyclic TAIL
/// recursion). If the head participates in a closed local recursion SCC -- a
/// set `S` of same-module functions reachable from the head over NON-tail `Call`
/// and/or TAIL `CallOnly` edges, closed under those edges, `|S| <=
/// RECURSION_SCC_MAX`, with the head ON an admitted cycle -- return the ordered
/// members (head first), each admitted (`recursion_admit`) and Y-depth-analysed.
/// Otherwise `None` (the caller runs the non-recursion inline/native/leaf path).
/// A depth-1 self-`Call` is the `|S|=1` case -- ONE code path, no self-only
/// special-casing.
///
/// Requiring the head to be on a cycle is what keeps a plain acyclic helper call
/// (`h -> g`, `g` a leaf) OUT of recursion mode: that is better served by the
/// inline/native path, which need not pay the burst/unwind machinery.
///
/// CYCLE ADMISSION (the tail-call-cycle increment). Two cycle shapes admit:
///   * a NON-TAIL cycle: any `Call` edge back to the head (a self-`Call` is the
///     length-1 case; a partner `Call` is mutual non-tail recursion), or
///   * a MULTI-FUNCTION TAIL cycle: a `CallOnly` edge back to the head from a
///     DIFFERENT member (e.g. `p` tail-calls `q`, `q` tail-calls `p`).
///
/// A pure SELF-tail loop (the head tail-calling ITSELF, `|S|==1`) is NOT
/// admitted here: it is the S3b native reduction-yielding loop (lowered as a
/// tight backedge in `compile_one`), not the burst/unwind recursion path. The
/// self-tail edge sets neither flag below, so a head whose only cycle is a
/// self-`CallOnly` falls through to `compile_one`'s S3b handling. A self-`Call`
/// (non-tail) DOES admit (increment 1); a head mixing a self-`Call` with a
/// self-`CallOnly` admits via the `Call` edge and the `CallOnly` lowers as a
/// recursion-mode member tail call (correct, just not the tightest loop).
/// Within the forward-reachable set `order` (built by `recursion_scc`'s BFS from
/// the head), return the entry labels of the functions from which `head_label`
/// is reachable BACK over local `Call`/`CallOnly` edges. Intersected with `order`
/// this is the head's strongly-connected component -- the members mutually
/// recursive with the head. Any cycle through the head stays inside `order`, so
/// reverse edges are computed over `order` alone.
fn scc_members_reaching_head(
    head_label: u32,
    order: &[&FunctionIr],
    module: &DreamModule,
) -> HashSet<u32> {
    let in_order: HashSet<u32> = order.iter().map(|f| f.entry.0).collect();
    // reverse[callee] = callers of `callee` that are themselves in `order`.
    let mut reverse: HashMap<u32, Vec<u32>> = HashMap::new();
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let tgt = match instr {
                Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
                _ => continue,
            };
            if in_order.contains(&tgt) {
                reverse.entry(tgt).or_default().push(f.entry.0);
            }
        }
    }
    let mut reached: HashSet<u32> = HashSet::new();
    reached.insert(head_label);
    let mut stack = vec![head_label];
    while let Some(n) = stack.pop() {
        if let Some(preds) = reverse.get(&n) {
            for &p in preds {
                if reached.insert(p) {
                    stack.push(p);
                }
            }
        }
    }
    reached
}

fn recursion_scc(
    module: &DreamModule,
    head: &FunctionIr,
    bif_table: &BifTable,
) -> Option<Vec<SccMember>> {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();

    // BFS the local call graph over NON-tail `Call` AND tail `CallOnly` edges
    // from the head. `order` is discovery order (head first); `in_set` dedups by
    // entry label. A `Call`/`CallOnly` target that does not resolve to a local
    // function, or whose arity disagrees with the resolved function, is malformed
    // for a clean SCC -> bail (the non-recursion path handles it).
    // `head_on_cycle_call` is set by any `Call` edge back to the head (self or
    // mutual non-tail recursion). `head_on_tail_cycle_multi` is set by a
    // `CallOnly` edge back to the head from a DIFFERENT member (a multi-function
    // tail cycle); a self-tail edge sets NEITHER (S3b owns it).
    let mut in_set: HashSet<u32> = HashSet::new();
    in_set.insert(head.entry.0);
    let mut order: Vec<&FunctionIr> = vec![head];
    let mut queue: std::collections::VecDeque<&FunctionIr> = std::collections::VecDeque::new();
    queue.push_back(head);
    let mut head_on_cycle_call = false;
    let mut head_on_tail_cycle_multi = false;

    while let Some(f) = queue.pop_front() {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let (label, arity, is_tail) = match instr {
                Instruction::Call { label, arity } => (label, arity, false),
                Instruction::CallOnly { label, arity } => (label, arity, true),
                _ => continue,
            };
            let callee = label_map.get(&label.0)?;
            if callee.arity != *arity {
                return None;
            }
            if label.0 == head.entry.0 {
                if is_tail {
                    // A self-tail edge (head -> head via CallOnly) is S3b's
                    // territory; only a DIFFERENT member's tail edge to the head
                    // opens an admitted multi-function tail cycle.
                    if f.entry.0 != head.entry.0 {
                        head_on_tail_cycle_multi = true;
                    }
                } else {
                    head_on_cycle_call = true;
                }
            }
            if in_set.insert(label.0) {
                if in_set.len() > RECURSION_SCC_MAX {
                    return None;
                }
                order.push(callee);
                queue.push_back(callee);
            }
        }
    }

    if !(head_on_cycle_call || head_on_tail_cycle_multi) {
        return None;
    }

    // Restrict `order` (everything forward-reachable from the head) to the head's
    // TRUE SCC: keep only functions from which the head is reachable BACK, i.e.
    // mutually recursive with it. A one-way callee -- e.g. sieve's
    // list-comprehension helper `-sieve/1-lc$^0/1-0-/2`, which sieve calls but
    // which never calls sieve -- is NOT a recursion member; it lowers as a
    // non-member native call-out (planned in `compile_scc`). Without this,
    // a one-way callee's own opcodes (the helper's cold `call_ext_only
    // erlang:error/1`) would reject the whole SCC. The head is trivially in its
    // own SCC; a pure self-recursion stays the singleton, mutual recursion keeps
    // both partners.
    let reaches_head = scc_members_reaching_head(head.entry.0, &order, module);
    let order: Vec<&FunctionIr> = order
        .into_iter()
        .filter(|f| reaches_head.contains(&f.entry.0))
        .collect();

    // The member `(entry-label, arity)` set, for per-member call-target checks.
    // Both `Call` and `CallOnly` targets are members; `recursion_admit` admits a
    // member `CallOnly` (tail call) as well as a member `Call` (non-tail).
    let members: HashSet<(u32, u32)> = order.iter().map(|f| (f.entry.0, f.arity)).collect();

    let cache_guarded_x_operands = head_on_tail_cycle_multi;

    // Admit every member (Tier set + verified Y-depth). Any rejection fails the
    // WHOLE SCC (sound: the interpreter is always a correct executor).
    let mut result = Vec::with_capacity(order.len());
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        let y_depth = recursion_admit(&module.instructions[s..e], &members, bif_table).ok()?;
        result.push(SccMember {
            func_ir: (*f).clone(),
            y_depth,
            cache_guarded_x_operands,
        });
    }
    Some(result)
}

/// The in-slice label targets an instruction may branch to (fail labels + select
/// cases), for the recursion-mode Y-depth join verification. Deopt-only ops
/// (`get_tuple_element`, `put_map_*`, ...) branch to the shadow unwind block, not
/// an in-slice label, so they contribute no target here. `NO_FAIL` (label 0) is
/// filtered by the caller.
fn branch_target_labels(instr: &Instruction) -> Vec<u32> {
    match instr {
        Instruction::GcBif2 { fail, .. }
        | Instruction::Bif2 { fail, .. }
        | Instruction::GcBif1 { fail, .. }
        | Instruction::Bif1 { fail, .. }
        | Instruction::IsEqExact { fail, .. }
        | Instruction::IsGe { fail, .. }
        | Instruction::IsLt { fail, .. }
        | Instruction::IsInteger { fail, .. }
        | Instruction::IsAtom { fail, .. }
        | Instruction::IsPid { fail, .. }
        | Instruction::IsList { fail, .. }
        | Instruction::IsNil { fail, .. }
        | Instruction::IsNonemptyList { fail, .. }
        | Instruction::IsTuple { fail, .. }
        | Instruction::IsMap { fail, .. }
        | Instruction::IsFloat { fail, .. }
        | Instruction::IsNumber { fail, .. }
        | Instruction::IsBinary { fail, .. }
        | Instruction::IsReference { fail, .. }
        | Instruction::IsPort { fail, .. }
        | Instruction::IsFunction { fail, .. }
        | Instruction::IsBoolean { fail, .. }
        | Instruction::IsBitstring { fail, .. }
        | Instruction::IsFunction2 { fail, .. }
        | Instruction::TestArity { fail, .. }
        | Instruction::IsTaggedTuple { fail, .. }
        | Instruction::HasMapFields { fail, .. }
        | Instruction::GetMapElements { fail, .. }
        | Instruction::IsAnyNativeRecord { fail, .. }
        | Instruction::IsNativeRecord { fail, .. }
        | Instruction::GetRecordElements { fail, .. }
        | Instruction::IsRecordAccessible { fail, .. }
        | Instruction::GetRecordField { fail, .. }
        | Instruction::BsStartMatch3 { fail, .. }
        | Instruction::BsStartMatch4 { fail, .. }
        | Instruction::BsMatch { fail, .. }
        | Instruction::BsGetBinary2 { fail, .. } => vec![fail.0],
        Instruction::SelectVal { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        Instruction::SelectTupleArity { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        _ => Vec::new(),
    }
}

/// True if `instr`'s recursion-mode codegen TERMINATES the current basic block
/// (so the textual fall-through is unreachable). Mirrors what `emit_instrs`
/// emits: `Return` returns, `select_*` and the native-record guards jump away,
/// `func_info` unwinds. (`func_info` never appears in a head slice -- the slice
/// ends before the next function's prologue -- but is handled for safety.)
fn recursion_terminates_block(instr: &Instruction) -> bool {
    // W3b: a never-returning erlang:error/1 / nif_error/1 call-out jumps to the
    // unwind block and never falls through, so the textual fall-through is
    // unreachable (like `raise`). Marking it a terminator keeps the depth-join
    // check from spuriously rejecting the (dead) code after a base-clause error
    // tail.
    if is_never_returning_error_call(instr) {
        return true;
    }
    matches!(
        instr,
        Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::SelectVal { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
    )
}

/// Compute the pre-instruction Y-frame depth for an acyclic leaf/inlining
/// body. Heap-reservation unwinds need this per-activation length because every
/// inlined function shares one native Y-stack. Treating the total native stack
/// length as the current frame would merge callers and callees into one BEAM
/// activation when the interpreter reconstructs the call stack.
fn leaf_y_depth(instrs: &[Instruction]) -> Result<Vec<usize>, &'static str> {
    let mut depth = vec![0usize; instrs.len()];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open = 0usize;
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            match label_depth.get(n) {
                Some(&expected) => {
                    if reachable && y_open != expected {
                        return Err("leaf-y-depth-join");
                    }
                    y_open = expected;
                }
                None => {
                    label_depth.insert(*n, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;
        match instr {
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            _ => {}
        }

        for target in branch_target_labels(instr) {
            if target == 0 {
                continue;
            }
            match label_depth.get(&target) {
                Some(&expected) if expected != y_open => {
                    return Err("leaf-y-depth-branch");
                }
                Some(_) => {}
                None => {
                    label_depth.insert(target, y_open);
                }
            }
        }

        reachable = !recursion_terminates_block(instr);
    }

    Ok(depth)
}

/// Admit ONE recursion-SCC member and produce its per-instruction PRE-execution
/// Y-depth (the number of live Y slots), used as the compile-time spill length
/// at every unwind site. `members` is the `(entry-label, arity)` set of the whole
/// SCC (a self-recursion is the singleton case). Rejects (falling the whole SCC
/// back to the interpreter, which is always sound) if: a `Call` targets a
/// non-member; a `CallOnly` targets a non-member, or has a non-empty live Y frame
/// at the call (a defensive fence -- valid BEAM tail calls always clean their
/// frame); a `Trim` appears (its Y-depth effect is not modelled by the JIT's
/// no-op lowering); any op outside the Tier-1/Tier-2 support set appears; or the
/// Y-depth cannot be statically verified consistent at a control-flow join. A
/// `CallOnly` to a fellow member IS admitted (the tail-call-cycle increment): it
/// lowers as a budget-checked native tail call that unwinds on budget exhaustion
/// (spill length 0 at the call site -- the Y frame is empty there).
fn recursion_admit(
    instrs: &[Instruction],
    members: &HashSet<(u32, u32)>,
    bif_table: &BifTable,
) -> Result<Vec<usize>, &'static str> {
    let n = instrs.len();
    let mut depth = vec![0usize; n];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open: usize = 0;
    // Whether the current point is reachable by fall-through (false right after a
    // block terminator, until the next label re-establishes reachability).
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n: ln } = instr {
            // Adopt (or verify) the depth established by branches into this label.
            match label_depth.get(ln) {
                Some(&d) => {
                    if reachable && y_open != d {
                        return Err("recursion-y-depth-join");
                    }
                    y_open = d;
                }
                None => {
                    label_depth.insert(*ln, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;

        match instr {
            Instruction::Call { .. } => {
                // A `Call` to a fellow SCC member lowers as a native member call
                // / fused CPS push. A NON-member `Call` (e.g. sieve's
                // list-comprehension helper) lowers as a native single-shot
                // call-out, provided `compile_scc` can plan the callee to a
                // single-shot native function; if it cannot, the whole SCC falls
                // back to the interpreter via the leaf path (see
                // `plan_recursion_call_outs`). Neither changes the Y-frame depth,
                // so admission does not distinguish them here.
            }
            Instruction::CallOnly { label, arity } => {
                // A tail call to a fellow SCC member lowers as a recursion-mode
                // native tail call (budget-checked, unwind-propagating). A tail
                // call to a NON-member rejects the whole SCC.
                if !members.contains(&(label.0, *arity)) {
                    return Err("recursion-call-only-nonmember");
                }
                // Defensive fence mirroring the S3b self-tail invariant: a
                // `CallOnly` in valid BEAM always has an empty live Y frame
                // (`call_only` has no frame, or `call_last N L D` lowers to
                // `Deallocate(N) + CallOnly`, driving `y_open` to 0 first). The
                // spill length at a tail-call unwind site is this instruction's
                // `y_depth` (= `y_open`); a non-zero value would lose the frame
                // on a mid-cycle yield, so reject defensively (the interpreter
                // is always a correct executor).
                if y_open != 0 {
                    return Err("recursion-call-only-y-open");
                }
            }
            Instruction::Trim { .. } => return Err("recursion-trim"),
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            other => {
                if let Some(name) = unsupported_name(other, bif_table) {
                    return Err(name);
                }
                for tgt in branch_target_labels(other) {
                    if tgt == 0 {
                        continue;
                    }
                    match label_depth.get(&tgt) {
                        Some(&d) => {
                            if d != y_open {
                                return Err("recursion-y-depth-branch");
                            }
                        }
                        None => {
                            label_depth.insert(tgt, y_open);
                        }
                    }
                }
            }
        }

        reachable = !recursion_terminates_block(instr);
    }

    Ok(depth)
}

fn process_branch_target_labels(instr: &Instruction) -> Vec<u32> {
    let mut labels = branch_target_labels(instr);
    match instr {
        Instruction::LoopRec { fail, .. } => labels.push(fail.0),
        Instruction::LoopRecEnd { start } | Instruction::Wait { start } => labels.push(start.0),
        _ => {}
    }
    labels
}

fn process_terminates_block(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::CallOnly { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::Wait { .. }
            | Instruction::SelectVal { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
    )
}

fn process_unsupported_name(
    func_ir: &FunctionIr,
    instr: &Instruction,
    bif_table: &BifTable,
    y_open: usize,
) -> Option<&'static str> {
    match instr {
        Instruction::LoopRec { dst, .. } => {
            if reg_is_y(*dst) {
                Some("process-LoopRec-YReg")
            } else {
                None
            }
        }
        Instruction::LoopRecEnd { .. }
        | Instruction::RemoveMessage
        | Instruction::Send
        | Instruction::Wait { .. } => None,
        // W3: the shared lowering builds a Y-register dst via a scratch X slot +
        // shim_move_x_y, valid in process mode too (the process X bank covers the
        // scratch slots), so a Y-dst put_tuple no longer forces the interpreter.
        Instruction::PutTuple { .. } => None,
        Instruction::CallOnly { label, arity } => {
            if label.0 == func_ir.entry.0 && *arity == func_ir.arity && y_open == 0 {
                None
            } else {
                Some("process-CallOnly")
            }
        }
        Instruction::WaitTimeout { .. } => Some("process-WaitTimeout"),
        Instruction::Timeout => Some("process-Timeout"),
        other => unsupported_name(other, bif_table),
    }
}

fn process_region_admit(
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Result<Vec<usize>, &'static str> {
    let n = instrs.len();
    let mut depth = vec![0usize; n];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open: usize = 0;
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n: ln } = instr {
            match label_depth.get(ln) {
                Some(&d) => {
                    if reachable && y_open != d {
                        return Err("process-y-depth-join");
                    }
                    y_open = d;
                }
                None => {
                    label_depth.insert(*ln, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;

        if let Some(name) = process_unsupported_name(func_ir, instr, bif_table, y_open) {
            return Err(name);
        }

        match instr {
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            _ => {}
        }

        for tgt in process_branch_target_labels(instr) {
            if tgt == 0 {
                continue;
            }
            match label_depth.get(&tgt) {
                Some(&d) => {
                    if d != y_open {
                        return Err("process-y-depth-branch");
                    }
                }
                None => {
                    label_depth.insert(tgt, y_open);
                }
            }
        }

        reachable = !process_terminates_block(instr);
    }

    Ok(depth)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// One imported helper-call signature shared by every call in an emitted body.
struct HelperCallAbi {
    signature: SigRef,
}

/// Call a stable runtime-helper ordinal and return its i64 result.
macro_rules! call_helper {
    ($builder:expr, $abi:expr, $id:expr, $a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr) => {{ emit_helper_call($builder, $abi, $id, [$a0, $a1, $a2, $a3, $a4]) }};
}
use call_helper;

fn emit_helper_call(
    builder: &mut FunctionBuilder<'_>,
    abi: &HelperCallAbi,
    helper: NativeHelper,
    args: [Value; 5],
) -> Value {
    let runtime = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        args[1],
        CODE_CTX_RUNTIME_OFFSET,
    );
    let entries = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        runtime,
        RUNTIME_CTX_HELPERS_OFFSET,
    );
    let ordinal = usize::try_from(helper.ordinal().get()).expect("helper ordinal fits usize");
    let byte_offset = ordinal
        .checked_mul(std::mem::size_of::<RuntimeHelperBinding>())
        .and_then(|offset| offset.checked_add(RuntimeHelperBinding::ADDRESS_OFFSET))
        .and_then(|offset| i32::try_from(offset).ok())
        .expect("runtime-helper address offset fits i32");
    let address = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        entries,
        byte_offset,
    );
    let call = builder.ins().call_indirect(abi.signature, address, &args);
    builder.inst_results(call)[0]
}

/// Emit the cross-module `CallExt` hot-swap epoch guard (P1), leaving the builder
/// positioned on a fresh, sealed "epoch unchanged" block.
///
/// Emits an inline SeqCst `atomic_load` of the owning VM's
/// [`dreamvm_interp::CodeLoadEpoch`] (resolved through the current immutable
/// runtime/code binding), compares to the
/// compile-time snapshot `epoch0`, and branches to `deopt_block` when they differ
/// -- so a hot code reload since compile time re-runs the region in the
/// interpreter (which re-resolves the callee through the live `module_table`)
/// rather than calling the baked, now-stale native entry.
///
/// This replaces a call/ret to `shim_code_load_epoch` (which itself called out to
/// `code_load_epoch` -- two non-inlinable frames per `CallExt` site) with one
/// load. Correctness is preserved on both axes the shim provided:
///
///   - MEMORY ORDER: `atomic_load` is SeqCst, stronger than the Acquire
///     `code_load_epoch` used, and it creates happens-before edges Cranelift will
///     not reorder the guard across (the doc contract of the opcode). So observing
///     the reload's Release epoch bump here still implies the newly
///     installed `module_table` code is visible -- the exact pairing the shim's
///     opaque-call Acquire load gave.
///   - OBSERVATION BOUNDARY: the load is emitted PER `CallExt` SITE and reads the
///     LIVE global each time the guard runs, so a concurrent mid-region bump is
///     observed at the next external-call boundary -- OTP late-binding semantics,
///     unchanged from the per-site shim call. Pinned by
///     `tests/callext_epoch_guard.rs`.
fn emit_ext_epoch_guard(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    epoch0: u64,
    deopt_block: Block,
) {
    let runtime_ctx = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        CODE_CTX_RUNTIME_OFFSET,
    );
    let addr = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime_ctx,
        RUNTIME_CTX_EPOCH_OFFSET,
    );
    let cur = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), addr);
    let e0 = builder.ins().iconst(I64, epoch0 as i64);
    let changed = builder.ins().icmp(IntCC::NotEqual, cur, e0);
    let guard_ok = builder.create_block();
    builder.ins().brif(changed, deopt_block, &[], guard_ok, &[]);
    builder.switch_to_block(guard_ok);
    builder.seal_block(guard_ok);
}

/// Load one persistent dispatch-slot address from the current code binding.
fn emit_ext_slot_addr(builder: &mut FunctionBuilder<'_>, ctx_ptr: Value, ordinal: usize) -> Value {
    let slots = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), ctx_ptr, CODE_CTX_SLOTS_OFFSET);
    let offset = i32::try_from(ordinal * std::mem::size_of::<usize>())
        .expect("dispatch-slot ordinal offset fits i32");
    builder
        .ins()
        .load(I64, MemFlagsData::trusted(), slots, offset)
}

/// Keep a heap-reservation unwind inside its module boundary.
///
/// [`dreamvm_interp::UnwoundFrame`] stores an instruction offset but not the
/// module that owns it. A native cross-module callee therefore cannot hand its
/// unwind record directly to the caller's interpreter. Cross-module regions
/// are admitted only when whole-region replay is safe, so reinterpret this one
/// status as a deopt; `execute_jit` restores the entry arguments and the live
/// interpreter reaches the same heap check through the ordinary module table.
fn emit_ext_unwind_deopt_guard(
    builder: &mut FunctionBuilder<'_>,
    status: cranelift_codegen::ir::Value,
) {
    let is_unwind = builder
        .ins()
        .icmp_imm(IntCC::Equal, status, i64::from(JITFRAME_UNWIND));
    let deopt = builder.create_block();
    let keep_status = builder.create_block();
    builder.ins().brif(is_unwind, deopt, &[], keep_status, &[]);
    builder.switch_to_block(deopt);
    builder.seal_block(deopt);
    let deopt_status = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
    builder.ins().return_(&[deopt_status]);
    builder.switch_to_block(keep_status);
    builder.seal_block(keep_status);
}

fn emit_move(
    builder: &mut FunctionBuilder<'_>,
    state: &mut State,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src: &Operand,
    dst: Register,
) {
    match (src, dst) {
        (Operand::Register(Register::X(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::X(s)), Register::Y(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Literal(t), Register::X(d)) => {
            let ptr = state.pin_literal(t.as_term().clone());
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
        }
        (Operand::Literal(t), Register::Y(d)) => {
            let ptr = state.pin_literal(t.as_term().clone());
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralY,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::Y(d)) => {
            // Y->Y: use X[1023] as scratch.
            let sv = builder.ins().iconst(I64, *s as i64);
            let scratch = builder.ins().iconst(I64, 1023i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                scratch,
                zero
            );
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                scratch,
                dv,
                zero
            );
        }
    }
}

fn emit_move_x_y_shim(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
) {
    let sv = builder.ins().iconst(I64, src_x as i64);
    let dv = builder.ins().iconst(I64, dst_y as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::MoveXY,
        frame_ptr,
        ctx_ptr,
        sv,
        dv,
        zero
    );
}

fn emit_inline_allocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let ok = builder.create_block();

    if lattice.active {
        let fail = builder.create_block();
        builder.ins().brif(has_space, ok, &[], fail, &[]);
        builder.seal_block(fail);
        builder.switch_to_block(fail);
        store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        builder.ins().jump(deopt_block, &[]);
    } else {
        builder.ins().brif(has_space, ok, &[], deopt_block, &[]);
    }

    builder.seal_block(ok);
    builder.switch_to_block(ok);
    let next = builder.ins().iadd_imm(len, 1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, 2);
}

/// Adjust the native activation's BEAM-visible Y + saved-CP occupancy.
///
/// The compiler calls this only on validated frame transitions, so negative
/// deltas cannot underflow. General Allocate/Deallocate paths update the same
/// field in their shims; this helper keeps the inline and typed hot paths
/// equivalent without adding a call.
fn adjust_native_stack_words(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    delta: i64,
) {
    let current = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
    let next = builder.ins().iadd_imm(current, delta);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
}

fn emit_inline_deallocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
) {
    let done = builder.create_block();
    let check = builder.create_block();
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let has_live = builder.ins().icmp_imm(IntCC::UnsignedGreaterThan, len, 0);
    builder.ins().brif(has_live, check, &[], done, &[]);

    builder.seal_block(check);
    builder.switch_to_block(check);
    let new_len = builder.ins().iadd_imm(len, -1);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let slot = builder.ins().iadd(y_base, offset);
    let word = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_immediate = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, tag, HEAP_TAG_MAX as i64);
    let fast = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(is_immediate, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let nil = builder.ins().iconst(I64, NIL_WORD as i64);
    builder.ins().store(MemFlagsData::trusted(), nil, slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, -2);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::Deallocate,
        frame_ptr,
        ctx_ptr,
        one,
        zero,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

fn emit_inline_move_x_y_immediate(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
    lattice: &UnboxedLattice,
) {
    let done = builder.create_block();
    let in_bounds_block = builder.create_block();
    let y_len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let in_bounds = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, y_len, dst_y as i64);
    builder
        .ins()
        .brif(in_bounds, in_bounds_block, &[], done, &[]);

    builder.seal_block(in_bounds_block);
    builder.switch_to_block(in_bounds_block);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let slot_index = builder.ins().iadd_imm(y_len, -1 - dst_y as i64);
    let offset = builder.ins().ishl_imm(slot_index, 3);
    let y_slot = builder.ins().iadd(y_base, offset);
    let old_word = builder.ins().load(I64, MemFlagsData::trusted(), y_slot, 0);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_immediate =
        builder
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, old_tag, HEAP_TAG_MAX as i64);

    let old_ok = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(old_immediate, old_ok, &[], slow, &[]);

    builder.seal_block(old_ok);
    builder.switch_to_block(old_ok);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        let high_check = builder.create_block();
        let fast = builder.create_block();
        let low_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, raw, FIXNUM_MIN);
        builder.ins().brif(low_ok, high_check, &[], slow, &[]);

        builder.seal_block(high_check);
        builder.switch_to_block(high_check);
        let high_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, raw, FIXNUM_MAX);
        builder.ins().brif(high_ok, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        let shifted = builder.ins().ishl_imm(raw, TAG_SHIFT as i64);
        let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
        builder
            .ins()
            .store(MemFlagsData::trusted(), tagged, y_slot, 0);
        builder.ins().jump(done, &[]);
    } else {
        let x_base = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
        let src_word = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), x_base, (src_x * 8) as i32);
        let src_tag = builder.ins().band_imm(src_word, TAG_MASK as i64);
        let src_immediate =
            builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, src_tag, HEAP_TAG_MAX as i64);
        let fast = builder.create_block();
        builder.ins().brif(src_immediate, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        builder
            .ins()
            .store(MemFlagsData::trusted(), src_word, y_slot, 0);
        builder.ins().jump(done, &[]);
    }

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, raw, src_x);
    }
    emit_move_x_y_shim(builder, helper_abi, frame_ptr, ctx_ptr, zero, src_x, dst_y);
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

// ---------------------------------------------------------------------------
// Tier-2 cross-op unboxed lattice (carry raw i61 accumulators across the S3b
// self-tail-loop backedge so the body operates on raw values, not tagged Terms)
// ---------------------------------------------------------------------------

/// Tracks X-registers whose current value is available as a raw i64 SSA value
/// (known fixnum), eliding the per-op load + tag-guard + shift-extract + store
/// roundtrip. Active within a self-tail loop body between the loop-header PHI
/// and the backedge flush.
///
/// The lattice has two soundness invariants:
///   1. **X-coherence at backedge / non-lattice read**: any X register in the
///      lattice may have a STALE boxed occupant in the slab (the body wrote the
///      raw SSA value to the lattice, not the slab). Before the backedge (for
///      yield coherence) or before any shim that reads the slab, the lattice
///      must be FLUSHED: `emit_store_int` writes the boxed value so the slab is
///      coherent again, using the inline fixnum store before the shim fallback.
///   2. **PHI correctness**: the loop-header PHI has one i64 block param per
///      accumulator. The entry edge guards each accumulator is fixnum at loop
///      entry (deopt otherwise); the backedge edge supplies the raw value from
///      the lattice (or loads + guards from the slab if the accumulator was
///      written outside the lattice and is not in the map). Both edges feed the
///      same block params, so the body sees a uniform raw SSA value for each
///      accumulator on every iteration.
#[derive(Default)]
struct UnboxedLattice {
    /// X-register index -> raw i64 SSA value. Present iff the register's current
    /// value is a known fixnum available as a raw SSA value.
    vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// X-register index -> proven signed lower bound for the raw value.
    x_lower_bounds: HashMap<usize, i64>,
    /// Y-register index -> raw i64 SSA value. Used by the typed fused-recursion
    /// path for the single saved continuation payload, avoiding a hot boxed
    /// Y-stack store/load pair.
    y_vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// Y-register index -> proven signed lower bound for the raw value.
    y_lower_bounds: HashMap<usize, i64>,
    /// Whether the loop-header PHI is established. When true, the fixnum-arith
    /// fast path records its raw result in `vals` and skips the X-slab store
    /// (the box is deferred to the backedge flush or a non-lattice read). When
    /// false, the fast path stores through `emit_store_int`.
    active: bool,
    /// Whether a successful fixnum guard on an X operand may populate `vals`.
    /// Used only for recursion-mode tail cycles; broad caching regresses
    /// non-tail recursion by changing more branch-local code shape than it
    /// saves.
    cache_guarded_x_operands: bool,
}

fn set_lattice_x(lattice: &mut UnboxedLattice, x: usize, value: cranelift_codegen::ir::Value) {
    lattice.vals.insert(x, value);
    lattice.x_lower_bounds.remove(&x);
}

fn set_lattice_x_with_lower(
    lattice: &mut UnboxedLattice,
    x: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_x(lattice, x, value);
    if let Some(lower) = lower {
        lattice.x_lower_bounds.insert(x, lower);
    }
}

fn remove_lattice_x(lattice: &mut UnboxedLattice, x: usize) {
    lattice.vals.remove(&x);
    lattice.x_lower_bounds.remove(&x);
}

fn set_lattice_y(lattice: &mut UnboxedLattice, y: usize, value: cranelift_codegen::ir::Value) {
    lattice.y_vals.insert(y, value);
    lattice.y_lower_bounds.remove(&y);
}

fn set_lattice_y_with_lower(
    lattice: &mut UnboxedLattice,
    y: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_y(lattice, y, value);
    if let Some(lower) = lower {
        lattice.y_lower_bounds.insert(y, lower);
    }
}

fn remove_lattice_y(lattice: &mut UnboxedLattice, y: usize) {
    lattice.y_vals.remove(&y);
    lattice.y_lower_bounds.remove(&y);
}

fn clear_lattice_x(lattice: &mut UnboxedLattice) {
    lattice.vals.clear();
    lattice.x_lower_bounds.clear();
}

fn clear_lattice_y(lattice: &mut UnboxedLattice) {
    lattice.y_vals.clear();
    lattice.y_lower_bounds.clear();
}

fn clear_lattice_values(lattice: &mut UnboxedLattice) {
    clear_lattice_x(lattice);
    clear_lattice_y(lattice);
}

fn tighten_x_lower_bound(lattice: &mut UnboxedLattice, x: usize, lower: i64) {
    if !lattice.vals.contains_key(&x) {
        return;
    }
    lattice
        .x_lower_bounds
        .entry(x)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

fn tighten_y_lower_bound(lattice: &mut UnboxedLattice, y: usize, lower: i64) {
    if !lattice.y_vals.contains_key(&y) {
        return;
    }
    lattice
        .y_lower_bounds
        .entry(y)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

/// Determine whether a self-tail loop body is eligible for the unboxed lattice.
///
/// The check is a conservative path-sensitive abstract interpretation: it
/// tracks which X-registers are "known fixnum" (in the lattice), starting with
/// the accumulators `x[0..arity]`. A register enters the lattice when written
/// by a fixnum-arith op (`+`/`-`/`*` with classifiable operands, X-reg dst) or a
/// `Move` from another lattice register / fixnum literal. Any other write
/// removes that X-register from the lattice.
///
/// The load-bearing check is at the self-tail backedge: every accumulator must
/// be known fixnum on every path that reaches the backedge. Exit paths
/// (`Return`, non-self tail calls, deopt-only labels) may write non-fixnum
/// accumulator values because those values cannot feed the loop-header PHI.
fn lattice_eligible(
    instrs: &[Instruction],
    self_loop: SelfLoop,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) -> bool {
    lattice_eligible_for_ext(instrs, self_loop.label, self_loop.arity, bif_table, ext)
}

fn leaf_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    let mut saw_fast_arith = false;
    for instr in instrs {
        match instr {
            Instruction::Label { .. }
            | Instruction::FuncInfo { .. }
            | Instruction::Line { .. }
            | Instruction::TestHeap { .. }
            | Instruction::Return => {}
            Instruction::Move { src, dst } if leaf_lattice_move_eligible(src, *dst) => {}
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. }
                if fixnum_arith_write(*bif, a, b, *dst, bif_table) =>
            {
                saw_fast_arith = true;
            }
            _ => return false,
        }
    }
    saw_fast_arith
}

fn leaf_lattice_move_eligible(src: &Operand, dst: Register) -> bool {
    matches!(dst, Register::X(_))
        && match src {
            Operand::Register(Register::X(_)) => true,
            Operand::Literal(t) => t.as_int().is_some(),
            _ => false,
        }
}

fn segment_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    instrs.iter().any(|instr| match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            fixnum_arith_write(*bif, a, b, *dst, bif_table)
        }
        _ => false,
    })
}

fn fixnum_arith_write(
    bif: dreamvm_term::BifRef,
    a: &Operand,
    b: &Operand,
    dst: Register,
    bif_table: &BifTable,
) -> bool {
    matches!(dst, Register::X(_))
        && bif_table
            .int_fast_op(bif)
            .map(|op| matches!(op, IntFastOp::Add | IntFastOp::Sub | IntFastOp::Mul))
            .unwrap_or(false)
        && classify_fixnum_operand(a).is_some()
        && classify_fixnum_operand(b).is_some()
}

#[cfg(test)]
fn lattice_eligible_for(
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
) -> bool {
    lattice_eligible_for_ext(
        instrs,
        loop_label,
        loop_arity,
        bif_table,
        &ExtCallCtx::default(),
    )
}

#[derive(Clone, Default)]
struct LatticeFacts {
    x: HashSet<usize>,
    y: HashSet<usize>,
}

fn lattice_eligible_for_ext(
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) -> bool {
    let arity = loop_arity as usize;
    let mut labels = HashMap::new();
    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            labels.insert(*n, idx);
        }
    }

    let mut work = VecDeque::new();
    work.push_back((
        0usize,
        LatticeFacts {
            x: (0..arity).collect::<HashSet<usize>>(),
            y: HashSet::new(),
        },
    ));
    let mut seen: HashSet<(usize, Vec<usize>, Vec<usize>)> = HashSet::new();
    let mut reached_backedge = false;

    while let Some((idx, mut facts)) = work.pop_front() {
        if idx >= instrs.len() {
            continue;
        }
        let mut key_x: Vec<usize> = facts.x.iter().copied().collect();
        let mut key_y: Vec<usize> = facts.y.iter().copied().collect();
        key_x.sort_unstable();
        key_y.sort_unstable();
        if !seen.insert((idx, key_x, key_y)) {
            continue;
        }

        let instr = &instrs[idx];
        let before = facts.clone();
        lattice_transfer(instr, &mut facts, bif_table, ext);
        let branch_facts = lattice_branch_known(instr, &before, &facts);

        if matches!(instr, Instruction::CallOnly { label, arity: a }
            if label.0 == loop_label && *a == loop_arity)
        {
            reached_backedge = true;
            if !(0..arity).all(|i| facts.x.contains(&i)) {
                return false;
            }
            continue;
        }

        match instr {
            Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::ApplyLast { .. } => {}
            Instruction::Jump { label } => {
                push_lattice_label(&labels, &mut work, label.0, &facts);
            }
            Instruction::SelectVal { .. } | Instruction::SelectTupleArity { .. } => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
            }
            _ => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
                work.push_back((idx + 1, facts));
            }
        }
    }

    reached_backedge
}

fn push_lattice_label(
    labels: &HashMap<u32, usize>,
    work: &mut VecDeque<(usize, LatticeFacts)>,
    label: u32,
    facts: &LatticeFacts,
) {
    if label == 0 {
        return;
    }
    if let Some(&target) = labels.get(&label) {
        work.push_back((target, facts.clone()));
    }
}

fn lattice_branch_known<'a>(
    instr: &Instruction,
    before: &'a LatticeFacts,
    after: &'a LatticeFacts,
) -> &'a LatticeFacts {
    match instr {
        Instruction::GcBif2 { .. }
        | Instruction::Bif2 { .. }
        | Instruction::GcBif1 { .. }
        | Instruction::Bif1 { .. }
        | Instruction::GcBif3 { .. }
        | Instruction::Bif3 { .. }
        | Instruction::GetMapElements { .. }
        | Instruction::GetRecordElements { .. }
        | Instruction::GetRecordField { .. } => before,
        _ => after,
    }
}

fn lattice_transfer(
    instr: &Instruction,
    facts: &mut LatticeFacts,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) {
    let invalidate_x = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::X(i) = reg {
            facts.x.remove(&(i as usize));
        }
    };
    let invalidate_y = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::Y(i) = reg {
            facts.y.remove(&(i as usize));
        }
    };

    match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            if let Register::X(i) = dst {
                let i = *i as usize;
                let fast = fixnum_arith_write(*bif, a, b, *dst, bif_table);
                if fast {
                    facts.x.insert(i);
                } else {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::X(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Literal(t) if t.as_int().is_some() => {
                    facts.x.insert(i);
                }
                _ => {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::Y(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Literal(t) if t.as_int().is_some() => {
                    facts.y.insert(i);
                }
                _ => {
                    facts.y.remove(&i);
                }
            }
        }
        Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. } => {
            facts.y.clear();
        }
        instr if is_static_append_call_ext(instr) => {
            facts.x.remove(&0);
        }
        Instruction::CallExt { .. } if raw_ext_fixnum_for_instr(ext, instr).is_some() => {
            let raw = raw_ext_fixnum_for_instr(ext, instr).expect("checked above");
            facts.x.insert(raw.dst_x);
        }
        Instruction::GcBif1 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetHd { dst, .. }
        | Instruction::GetTl { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::PutMapAssoc { dst, .. }
        | Instruction::PutMapExact { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::LoopRec { dst, .. }
        | Instruction::RecvMarkerReserve { dst } => {
            invalidate_x(*dst, facts);
            invalidate_y(*dst, facts);
        }
        Instruction::GetList { hd, tl, .. } => {
            invalidate_x(*hd, facts);
            invalidate_y(*hd, facts);
            invalidate_x(*tl, facts);
            invalidate_y(*tl, facts);
        }
        Instruction::GetMapElements { pairs, .. } => {
            for (_, dst) in pairs {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::GetRecordElements { elements, .. } => {
            for (_, dst) in elements {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::Swap {
            a: Register::X(a),
            b: Register::X(b),
        } => {
            let a = *a as usize;
            let b = *b as usize;
            let a_known = facts.x.contains(&a);
            let b_known = facts.x.contains(&b);
            match (a_known, b_known) {
                (true, true) => {}
                (true, false) => {
                    facts.x.remove(&a);
                    facts.x.insert(b);
                }
                (false, true) => {
                    facts.x.insert(a);
                    facts.x.remove(&b);
                }
                (false, false) => {}
            }
        }
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::NifStartBifIntercept { .. } => {
            // Native non-tail calls run over the caller's shared X bank. Until
            // eligibility has a callee-clobber summary, a call invalidates every
            // known X fact. The loop may regain eligibility by rewriting each
            // accumulator before the backedge.
            facts.x.clear();
            facts.y.clear();
        }
        Instruction::Send => {
            facts.x.remove(&0);
        }
        _ => {}
    }
}

/// Box every lattice value back into the X slab, then clear the lattice. Called
/// before the backedge (yield coherence: on a budget-yield the loop state must
/// be live in X), and before any shim that reads the slab directly (a
/// non-lattice op reading a register whose boxed occupant is stale).
#[allow(clippy::too_many_arguments)]
fn flush_lattice(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &mut UnboxedLattice,
) {
    store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
    clear_lattice_values(lattice);
}

#[allow(clippy::too_many_arguments)]
fn store_lattice_values(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
) {
    for (&i, &v) in lattice.vals.iter() {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, i);
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_lattice_x(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
    x: usize,
) {
    let Some(&v) = lattice.vals.get(&x) else {
        return;
    };
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, x);
}

fn emit_guarded_x_fixnum_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    x: usize,
) -> cranelift_codegen::ir::Value {
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, (x * 8) as i32);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
    let ok = builder.create_block();
    builder.ins().brif(is_fix, ok, &[], deopt_block, &[]);
    builder.seal_block(ok);
    builder.switch_to_block(ok);
    builder.ins().sshr_imm(word, TAG_SHIFT as i64)
}

fn record_lattice_operand(
    lattice: &mut UnboxedLattice,
    operand: &FixnumOperand,
    value: cranelift_codegen::ir::Value,
) {
    if !lattice.active || !lattice.cache_guarded_x_operands {
        return;
    }
    if let FixnumOperand::XReg(i) = operand {
        lattice.vals.entry(*i).or_insert(value);
    }
}

/// Store a raw integer result into an X slot.
///
/// The hot case is an in-range fixnum overwriting an existing fixnum. Both are
/// immediates, so codegen can write the tagged word directly without calling a
/// Rust shim or running a destructor. If the result needs bignum promotion or
/// the old slot owns heap data, branch to `shim_store_int`, which performs the
/// existing drop-safe store.
#[allow(clippy::too_many_arguments)]
fn emit_store_int(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    value: cranelift_codegen::ir::Value,
    dst_x: usize,
) {
    let low_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, FIXNUM_MIN);
    let high_check = builder.create_block();
    let slow = builder.create_block();
    let old_check = builder.create_block();
    let fast = builder.create_block();
    let done = builder.create_block();

    builder.ins().brif(low_ok, high_check, &[], slow, &[]);

    builder.seal_block(high_check);
    builder.switch_to_block(high_check);
    let high_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThanOrEqual, value, FIXNUM_MAX);
    builder.ins().brif(high_ok, old_check, &[], slow, &[]);

    builder.seal_block(old_check);
    builder.switch_to_block(old_check);
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let slot_offset = (dst_x * 8) as i32;
    let old_word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, slot_offset);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_is_fixnum = builder
        .ins()
        .icmp_imm(IntCC::Equal, old_tag, SMALL_TAG as i64);
    builder.ins().brif(old_is_fixnum, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let shifted = builder.ins().ishl_imm(value, TAG_SHIFT as i64);
    let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
    builder
        .ins()
        .store(MemFlagsData::trusted(), tagged, x_base, slot_offset);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreInt,
        frame_ptr,
        ctx_ptr,
        value,
        dst_v,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

// ---------------------------------------------------------------------------
// Tier-2 fixnum arithmetic fast path (increment 1: Add/Sub)
// ---------------------------------------------------------------------------

/// A `GcBif2`/`Bif2` operand as classified for the fixnum arithmetic fast path.
enum FixnumOperand {
    /// An X-register: its tagged word is loaded and fixnum-guarded at runtime.
    XReg(usize),
    /// A Y-register: its tagged word is loaded inline from the Y stack
    /// (`y_regs[y_len-1-i]`, bounds-checked) and fixnum-guarded at runtime.
    /// This is the hot shape of every BODY-recursive accumulation (`fib`'s
    /// `+` reads one operand from the frame it saved across the first
    /// recursive call), so it must not fall off to `shim_bif2`.
    YReg(usize),
    /// A compile-time fixnum literal: its extracted i61 value (no runtime guard).
    LitValue(i64),
}

/// Classify a `GcBif2`/`Bif2` operand for the fixnum fast path, or `None` to
/// fall back to the generic shim.
///
/// A non-integer literal (a float, atom, ...) returns `None`:
/// `+`/`-` on it is not integer arithmetic, so the generic BIF must run. A
/// fixnum literal is resolved to its value at compile time via [`Term::as_int`],
/// which is `Some` exactly for the i61 fixnum representation (a bignum in i64
/// range cannot exist under the demote invariant).
fn classify_fixnum_operand(op: &Operand) -> Option<FixnumOperand> {
    match op {
        Operand::Register(Register::X(i)) => Some(FixnumOperand::XReg(*i as usize)),
        Operand::Register(Register::Y(i)) => Some(FixnumOperand::YReg(*i as usize)),
        Operand::Literal(t) => t.as_int().map(FixnumOperand::LitValue),
    }
}

/// Emit the extracted i61 value for one fixnum operand, plus its runtime guard.
///
/// For an X-register, loads the tagged word inline from the slab (base at
/// `X_REGS_OFFSET`, 8-byte stride), returns the fixnum-tag predicate
/// (`word & TAG_MASK == SMALL_TAG`) for the caller to branch on, and the
/// arithmetic value (`word >> TAG_SHIFT`, signed). For a literal the value is a
/// compile-time constant and there is no guard.
///
/// For a Y-register the slot is top-relative (`y_regs[y_len - 1 - i]`, the
/// shared shim/interp convention), so the emitted code loads `y_len`,
/// BOUNDS-CHECKS `i < y_len` (branching to `deopt_block` on violation -- an
/// out-of-live-frame Y read never occurs in loader-accepted BEAM, but an
/// unchecked underflowing index would be an out-of-slab load, so the branch is
/// the cheap sound fence), computes the slot address, and loads the tagged
/// word -- then the same fixnum guard as X. This terminates the current block
/// (the bounds brif); the builder is left positioned on the in-bounds
/// continuation.
fn fixnum_operand_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fo: &FixnumOperand,
    lattice: &UnboxedLattice,
) -> (
    cranelift_codegen::ir::Value,
    Option<cranelift_codegen::ir::Value>,
) {
    match fo {
        FixnumOperand::LitValue(n) => (builder.ins().iconst(I64, *n), None),
        FixnumOperand::XReg(i) => {
            // Lattice hit: the register's raw i64 SSA value is already known
            // (it was guarded at the loop-header PHI entry, or it is the result
            // of a prior fixnum-arith op in this iteration). No load, no guard,
            // no extract: the value is used directly.
            if lattice.active
                && let Some(&v) = lattice.vals.get(i)
            {
                return (v, None);
            }
            let x_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
            let word = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), x_base, (*i * 8) as i32);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
        FixnumOperand::YReg(i) => {
            if lattice.active
                && let Some(&v) = lattice.y_vals.get(i)
            {
                return (v, None);
            }
            let y_len = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
            // Bounds fence: i < y_len, else deopt (the load below would
            // otherwise underflow the top-relative index and read outside the
            // live slab).
            let in_bounds = builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, y_len, *i as i64);
            let ok = builder.create_block();
            builder.ins().brif(in_bounds, ok, &[], deopt_block, &[]);
            builder.seal_block(ok);
            builder.switch_to_block(ok);
            let y_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
            // slot = y_len - 1 - i; addr = y_base + slot * 8.
            let slot = builder.ins().iadd_imm(y_len, -1 - (*i as i64));
            let off = builder.ins().ishl_imm(slot, 3);
            let addr = builder.ins().iadd(y_base, off);
            let word = builder.ins().load(I64, MemFlagsData::trusted(), addr, 0);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
    }
}

fn operand_lower_bound(lattice: &UnboxedLattice, operand: &FixnumOperand) -> Option<i64> {
    match operand {
        FixnumOperand::LitValue(n) => Some(*n),
        FixnumOperand::XReg(i) => lattice.x_lower_bounds.get(i).copied(),
        FixnumOperand::YReg(i) => lattice.y_lower_bounds.get(i).copied(),
    }
}

fn sub_literal_cannot_overflow(
    lattice: &UnboxedLattice,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> bool {
    let FixnumOperand::LitValue(rhs) = b else {
        return false;
    };
    if *rhs == 0 {
        return true;
    }
    *rhs > 0 && operand_lower_bound(lattice, a).is_some_and(|lower| lower >= *rhs)
}

fn arith_result_lower_bound(
    lattice: &UnboxedLattice,
    op: IntFastOp,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> Option<i64> {
    match op {
        IntFastOp::Sub => {
            let FixnumOperand::LitValue(rhs) = b else {
                return None;
            };
            let lhs = operand_lower_bound(lattice, a)?;
            lhs.checked_sub(*rhs)
        }
        _ => None,
    }
}

fn record_cmp_success_lower_bound(
    lattice: &mut UnboxedLattice,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
) {
    if !lattice.active {
        return;
    }
    match (cc, a, b) {
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::XReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::YReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        _ => {}
    }
}

/// Emit the fixnum `Add`/`Sub`/`Mul` fast path in place of a `shim_bif2` dispatch.
///
/// Both operands' i61 values are extracted (X-registers loaded + guarded,
/// literals folded, or -- when the unboxed lattice is active -- taken directly
/// from the lattice with no load/guard); each X-register guard chains to
/// `deopt_block` on a miss -- a non-fixnum operand is a *specialization* miss
/// (e.g. float arithmetic), NOT a BEAM guard failure, so it must re-run the
/// whole region in the interpreter rather than branch to the BIF fail label.
/// `Add`/`Sub` are exact in `i64` for two freshly-guarded i61 operands, so no
/// overflow check is needed when the lattice is INACTIVE; but the lattice
/// carries raw i64 accumulators across the S3b backedge, so when the lattice is
/// ACTIVE an operand may have grown beyond i61 and `Add`/`Sub` must detect
/// signed i64 overflow and deopt (the interpreter then builds the bignum). `Mul`
/// can overflow `i64` even for two i61 values, so it always deopts on overflow.
/// When the lattice is INACTIVE, `emit_store_int` writes an in-range fixnum
/// directly over an old fixnum slot and falls back to `shim_store_int` for
/// bignum promotion or heap-slot replacement, matching `IntFastOp::eval`. When
/// the lattice is ACTIVE, the raw result is recorded in the lattice and the box
/// is DEFERRED to the backedge flush (or a non-lattice read), so a chained
/// fixnum-arith op reads it with no load/guard/extract. On return the builder is
/// positioned on the fall-through (all-fixnum, non-overflowing) block, not
/// terminated.
fn emit_fixnum_arith(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    op: IntFastOp,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on `fast` (the all-fixnum path).
        let fast = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                fast
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            // `next`'s only predecessor is this guard's branch, known now.
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    // Now on the all-fixnum path (either `fast`, or -- when both operands are
    // literals -- the original current block).
    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);
    let r = match op {
        // For two freshly-guarded i61 operands the sum/difference cannot
        // overflow i64, so NO overflow check is needed when the lattice is
        // INACTIVE. When the lattice is ACTIVE it carries raw i64 accumulators
        // across the S3b backedge, so an operand may have grown beyond i61 over
        // iterations; detect signed i64 overflow and deopt so the interpreter
        // builds the bignum (mirrors the Mul overflow-deopt below).
        IntFastOp::Add => {
            if lattice.active {
                // Signed i64 overflow via the hardware flag: `sadd_overflow`
                // returns (sum, of) where `of` is set on signed over/underflow,
                // lowering to `add` + `seto` on x64 -- replacing the 4-op
                // xor-sign chain (bxor/bxor/band/icmp). Deopt on overflow so the
                // interpreter builds the bignum.
                let (sum, overflow) = builder.ins().sadd_overflow(va, vb);
                let ok = builder.create_block();
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                sum
            } else {
                // Two freshly-guarded i61 operands: the sum is exact in i64.
                builder.ins().iadd(va, vb)
            }
        }
        IntFastOp::Sub => {
            if lattice.active && !sub_literal_cannot_overflow(lattice, a, b) {
                // Signed i64 overflow via the hardware flag: `ssub_overflow`
                // returns (diff, of) set on signed over/underflow (`sub` + `seto`
                // on x64), replacing the xor-sign chain. Deopt so the interpreter
                // builds the bignum.
                let (diff, overflow) = builder.ins().ssub_overflow(va, vb);
                let ok = builder.create_block();
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                diff
            } else {
                builder.ins().isub(va, vb)
            }
        }
        // The product of two i61 values CAN exceed i64. Detect that with the
        // high half (`smulhi`): the low 64 bits are a faithful product iff the
        // high 64 bits equal the sign-extension of the low bits. On overflow,
        // DEOPT -- the interpreter's `IntFastOp::eval` `Mul` takes its `None`
        // (checked_mul overflow) branch and builds the full bignum. On no
        // overflow the i64 product goes to `store_int`, which boxes it as a
        // fixnum or (for an i61 < p <= i64 product) a bignum, matching eval's
        // `Some` branch (`Term::from(i64)`).
        IntFastOp::Mul => {
            let lo = builder.ins().imul(va, vb);
            let hi = builder.ins().smulhi(va, vb);
            let sign = builder.ins().sshr_imm(lo, 63);
            let overflow = builder.ins().icmp(IntCC::NotEqual, hi, sign);
            let no_overflow = builder.create_block();
            builder
                .ins()
                .brif(overflow, deopt_block, &[], no_overflow, &[]);
            builder.seal_block(no_overflow);
            builder.switch_to_block(no_overflow);
            lo
        }
        // Bitwise band/bor/bxor: NO overflow check. A bitwise op on two i64
        // values never grows beyond i64 (the result's magnitude is bounded by the
        // operands'), and for two sign-extended i61 operands the result is itself
        // i61 (bits 60..63 stay uniform), so it is a valid fixnum. When the
        // lattice is active an operand may sit in (i61, i64] (a prior op that did
        // not overflow i64); `va op vb` on i64 is still the exact two's-complement
        // result and `emit_store_int`/the flush promotes it to a bignum if it
        // exceeds fixnum range -- byte-identical to `IntFastOp::eval`'s
        // `Term::from(a & b)` (which likewise never overflows i64). This is why
        // the interpreter's IntFastOp added band/bor/bxor but deliberately left
        // bsl/bsr out (a shift CAN grow without bound).
        IntFastOp::Band => builder.ins().band(va, vb),
        IntFastOp::Bor => builder.ins().bor(va, vb),
        IntFastOp::Bxor => builder.ins().bxor(va, vb),
        // The caller gates on Add/Sub/Mul/Band/Bor/Bxor; no other op reaches here.
        _ => unreachable!("emit_fixnum_arith: op must be Add/Sub/Mul/Band/Bor/Bxor"),
    };
    if lattice.active {
        // Record the raw result in the lattice; the slab write is deferred to
        // the backedge flush (yield coherence) or a non-lattice read. A chained
        // fixnum-arith op reading `X[dst]` will take the lattice value directly,
        // eliding the load + guard + extract + store roundtrip.
        let lower = arith_result_lower_bound(lattice, op, a, b);
        set_lattice_x_with_lower(lattice, dst_x, r, lower);
    } else {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, r, dst_x);
    }
}

fn fixnum_cmp_cc(op: IntFastOp) -> Option<IntCC> {
    match op {
        IntFastOp::Lt => Some(IntCC::SignedLessThan),
        IntFastOp::Gt => Some(IntCC::SignedGreaterThan),
        IntFastOp::Le => Some(IntCC::SignedLessThanOrEqual),
        IntFastOp::Ge => Some(IntCC::SignedGreaterThanOrEqual),
        IntFastOp::Eq | IntFastOp::ExactEq => Some(IntCC::Equal),
        IntFastOp::Ne | IntFastOp::ExactNe => Some(IntCC::NotEqual),
        _ => None,
    }
}

fn small_int_select_cases(
    cases: &[(dreamvm_term::OffHeapTerm, Label)],
) -> Option<Vec<(i64, Label)>> {
    if cases.is_empty() || cases.len() > JIT_SMALL_INT_SELECT_MAX_CASES {
        return None;
    }
    cases
        .iter()
        .map(|(case, label)| case.as_int().map(|n| (n, *label)))
        .collect()
}

fn typed_hot_x0_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) -> cranelift_codegen::ir::Value {
    lattice
        .vals
        .get(&0)
        .copied()
        .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0))
}

fn typed_hot_y0_value(lattice: &UnboxedLattice) -> cranelift_codegen::ir::Value {
    *lattice
        .y_vals
        .get(&0)
        .expect("typed hot-state branch with live Y0 must carry a raw Y0 payload")
}

fn typed_hot_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    typed_label_y_lens: &HashMap<u32, usize>,
    lattice: &UnboxedLattice,
    typed_budget: &mut HotBudget,
    cont_len: Option<Value>,
) -> Vec<BlockArg> {
    let Some(&y_len) = typed_label_y_lens.get(&label.0) else {
        return Vec::new();
    };
    let mut args = Vec::with_capacity(3 + usize::from(y_len > 0));
    args.push(BlockArg::from(typed_hot_x0_value(
        builder,
        frame_ptr,
        deopt_block,
        lattice,
    )));
    if y_len > 0 {
        args.push(BlockArg::from(typed_hot_y0_value(lattice)));
    }
    args.push(BlockArg::from(typed_budget.value(builder)));
    args.push(BlockArg::from(typed_hot_cont_len_value(cont_len)));
    args
}

fn raw_lattice_branch_param_labels(
    instrs: &[Instruction],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
) -> HashSet<u32> {
    let mut supported = HashSet::new();
    let mut unsupported = HashSet::new();

    for instr in instrs {
        let is_supported = raw_lattice_supported_label_branch(instr);
        for label in branch_target_labels(instr) {
            if label == 0 || !label_blocks.contains_key(&(inst_id, label)) {
                continue;
            }
            if is_supported {
                supported.insert(label);
            } else {
                unsupported.insert(label);
            }
        }
    }

    supported
        .difference(&unsupported)
        .copied()
        .collect::<HashSet<u32>>()
}

fn raw_lattice_supported_label_branch(instr: &Instruction) -> bool {
    match instr {
        Instruction::IsEqExact { a, b, .. }
        | Instruction::IsGe { a, b, .. }
        | Instruction::IsLt { a, b, .. } => {
            classify_fixnum_operand(a).is_some() && classify_fixnum_operand(b).is_some()
        }
        _ => false,
    }
}

fn raw_lattice_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    raw_lattice_labels: &HashSet<u32>,
    arity: usize,
    lattice: &UnboxedLattice,
    raw_tail_budget: Option<&mut HotBudget>,
) -> Vec<BlockArg> {
    if !raw_lattice_labels.contains(&label.0) {
        return Vec::new();
    }
    let mut args = raw_lattice_x_branch_args(builder, frame_ptr, deopt_block, arity, lattice);
    if let Some(budget) = raw_tail_budget {
        args.push(BlockArg::from(budget.value(builder)));
    }
    args
}

fn raw_lattice_x_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    arity: usize,
    lattice: &UnboxedLattice,
) -> Vec<BlockArg> {
    let mut args = Vec::with_capacity(arity);
    for i in 0..arity {
        let value = lattice
            .vals
            .get(&i)
            .copied()
            .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, i));
        args.push(BlockArg::from(value));
    }
    args
}

/// Emit a small integer `select_val` as a direct native comparison chain.
///
/// This is limited to the small-table tier where the interpreter intentionally
/// stays linear. Large dense integer tables have a separate indexing policy in
/// `DreamModule`; a native branch chain there would trade one shim call for
/// larger generated code. A non-integer scrutinee is a specialization miss and
/// deopts to the interpreter, which preserves exact `select_val` semantics for
/// floats, atoms, and heap terms.
fn emit_small_int_select_val(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    state: &State,
    inst_id: u32,
    fail: &Label,
    cases: &[(i64, Label)],
    src: &FixnumOperand,
    lattice: &UnboxedLattice,
    typed_label_y_lens: Option<&HashMap<u32, usize>>,
    typed_budget: &mut HotBudget,
    typed_cont_len: Option<Value>,
) {
    let (value, guard) = fixnum_operand_value(builder, frame_ptr, deopt_block, src, lattice);
    if let Some(guard) = guard {
        let ok = builder.create_block();
        builder.ins().brif(guard, ok, &[], deopt_block, &[]);
        builder.seal_block(ok);
        builder.switch_to_block(ok);
    }

    for &(case_value, label) in cases {
        let case_v = builder.ins().iconst(I64, case_value);
        let eq = builder.ins().icmp(IntCC::Equal, value, case_v);
        let target = label_or_deopt(state, label, inst_id, deopt_block);
        let next = builder.create_block();
        let target_args = typed_label_y_lens
            .map(|lens| {
                typed_hot_label_branch_args(
                    builder,
                    frame_ptr,
                    deopt_block,
                    label,
                    lens,
                    lattice,
                    typed_budget,
                    typed_cont_len,
                )
            })
            .unwrap_or_default();
        builder.ins().brif(eq, target, &target_args, next, &[]);
        builder.seal_block(next);
        builder.switch_to_block(next);
    }

    let fail_block = label_or_deopt(state, *fail, inst_id, deopt_block);
    let fail_args = typed_label_y_lens
        .map(|lens| {
            typed_hot_label_branch_args(
                builder,
                frame_ptr,
                deopt_block,
                *fail,
                lens,
                lattice,
                typed_budget,
                typed_cont_len,
            )
        })
        .unwrap_or_default();
    builder.ins().jump(fail_block, &fail_args);
}

/// Emit the boolean-returning fixnum comparison BIF fast path.
///
/// For two fixnums, BEAM comparison BIFs reduce to a native signed integer
/// comparison. A non-fixnum operand is a specialization miss, so the region
/// deopts and the interpreter runs the full term-ordering or numeric-coercing
/// BIF. The result is a boolean atom stored into `X[dst]`, so any raw lattice
/// fact for that register is invalidated.
fn emit_fixnum_cmp_bool(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    let held = builder.ins().icmp(cc, va, vb);
    let true_block = builder.create_block();
    let false_block = builder.create_block();
    let cont = builder.create_block();
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    builder.ins().brif(held, true_block, &[], false_block, &[]);
    builder.seal_block(true_block);
    builder.seal_block(false_block);

    builder.switch_to_block(true_block);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        one,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.switch_to_block(false_block);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        zero,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.seal_block(cont);
    builder.switch_to_block(cont);
    remove_lattice_x(lattice, dst_x);
}

/// Emit the fixnum comparison-guard fast path (`IsLt`/`IsGe`/integer
/// `IsEqExact`) in place of a shim call.
///
/// Both operands' i61 values are extracted (X-registers loaded + fixnum-guarded,
/// literals folded); each guard chains to `deopt_block` on a miss. On the
/// all-fixnum path a native signed `icmp` (`cc`) decides the guard: for two
/// fixnums BEAM term order IS numeric order, so `SignedLessThan` /
/// `SignedGreaterThanOrEqual` reproduce `IsLt`/`IsGe`, and `Equal` reproduces
/// integer exact equality. The comparison branches straight to `fail_block`
/// (guard did not hold) or falls through to a fresh continuation. A non-fixnum
/// operand deopts the whole region -- a float/mixed/term comparison is valid,
/// not a BEAM failure, so the interpreter must run the real comparison. On
/// return the builder is positioned on the (sealed) continuation.
fn emit_fixnum_cmp(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fail_block: Block,
    fail_args: &[BlockArg],
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on the all-fixnum comparison block.
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);

    // All-fixnum path: the native comparison decides the guard.
    let held = builder.ins().icmp(cc, va, vb);
    let cont = builder.create_block();
    builder.ins().brif(held, cont, &[], fail_block, fail_args);
    builder.seal_block(cont);
    builder.switch_to_block(cont);
    record_cmp_success_lower_bound(lattice, cc, a, b);
}

/// Materialize two BIF arguments into X-register indices.
/// Literals are moved into X[1022] and X[1021] respectively.
/// Y-registers are never passed here: the pre-scan rejects them.
fn materialize_two(
    state: &mut State,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
    b: &Operand,
) -> (usize, usize) {
    let ai = match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source: spill Y[i] into scratch X[1022] via `move_y_x` (the same
        // immediate-before-use pattern as a literal spill), so the shim reads it
        // from X. Enables Y-frame arithmetic (e.g. fib's `+`/`-`).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(t) => {
            let ptr = state.pin_literal(t.as_term().clone());
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    };
    let bi = match b {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> scratch X[1021] (distinct from `a`'s 1022 so a two-Y
        // BIF does not alias).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1021
        }
        Operand::Literal(t) => {
            let ptr = state.pin_literal(t.as_term().clone());
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1021
        }
    };
    (ai, bi)
}

fn materialize_one(
    state: &mut State,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
) -> usize {
    match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> spill into scratch X[1022] via `move_y_x`.
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(t) => {
            let ptr = state.pin_literal(t.as_term().clone());
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    }
}

/// Extract X-register index or use `scratch` for Y-registers.
fn x_or_scratch(reg: Register, scratch: usize) -> usize {
    match reg {
        Register::X(i) => i as usize,
        Register::Y(_) => scratch,
    }
}

#[derive(Clone, Copy)]
enum HeapNeedFailure {
    /// Recursion and process-aware regions already own an instruction-boundary
    /// unwind/exit block with the right resume IP and Y-frame shape.
    Existing(Block),
    /// A leaf region resumes at this heap check instead of replaying the
    /// function's prefix. `y_len` is this activation's frame length, not the
    /// shared JIT Y-stack length, which may also contain inlined callers.
    LeafResume { resume_ip: usize, y_len: usize },
}

#[allow(clippy::too_many_arguments)]
fn emit_leaf_unwind_frames(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    current: InlineUnwindFrame,
    callers: &[InlineUnwindFrame],
) {
    for activation in std::iter::once(current).chain(callers.iter().rev().copied()) {
        let rip = builder.ins().iconst(I64, activation.resume_ip as i64);
        let y_len = builder.ins().iconst(I64, activation.y_len as i64);
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            y_len,
            zero
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_heap_need_check(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    words: u32,
    fast_native_stack: bool,
    failure: HeapNeedFailure,
    lattice: &UnboxedLattice,
    inline_unwind: &[InlineUnwindFrame],
) {
    if words == 0 {
        return;
    }

    let cont = builder.create_block();
    let (fail, owns_fail) = match failure {
        HeapNeedFailure::Existing(block) if !lattice.active => (block, false),
        _ => (builder.create_block(), true),
    };
    let next_stack = fast_native_stack.then(|| {
        // The typed fused-recursion admission whitelist contains only raw
        // fixnum arithmetic, guards, moves, and stack operations. It deopts on
        // overflow before a boxed integer can be allocated, so the entry-time
        // heap occupancy behind `fast_stack_limit` stays exact for this path.
        let current =
            builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
        let next = builder.ins().iadd_imm(current, i64::from(words));
        let limit = builder.ins().load(
            I64,
            MemFlagsData::trusted(),
            frame_ptr,
            FAST_STACK_LIMIT_OFFSET,
        );
        let fits = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next, limit);
        let slow = builder.create_block();
        builder.ins().brif(fits, cont, &[], slow, &[]);
        builder.switch_to_block(slow);
        builder.seal_block(slow);
        next
    });

    let need = builder.ins().iconst(I64, i64::from(words));
    let shortfall = call_helper!(
        builder,
        helper_abi,
        NativeHelper::HeapNeed,
        frame_ptr,
        ctx_ptr,
        need,
        zero,
        zero
    );
    builder.ins().brif(shortfall, fail, &[], cont, &[]);

    if owns_fail {
        builder.switch_to_block(fail);
        builder.seal_block(fail);
        if lattice.active {
            store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        }
        match failure {
            HeapNeedFailure::Existing(block) => {
                builder.ins().jump(block, &[]);
            }
            HeapNeedFailure::LeafResume { resume_ip, y_len } => {
                emit_leaf_unwind_frames(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    InlineUnwindFrame { resume_ip, y_len },
                    inline_unwind,
                );
                let unwind = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
                builder.ins().return_(&[unwind]);
            }
        }
    }

    builder.switch_to_block(cont);
    builder.seal_block(cont);
    if let Some(next) = next_stack {
        builder
            .ins()
            .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
    }
}

/// Get the Cranelift Block for a label within inline instance `inst_id`, or the
/// deopt block if the label is `NO_FAIL` (0) or not defined in this instance.
fn label_or_deopt(state: &State, label: Label, inst_id: u32, deopt: Block) -> Block {
    if label.0 == 0 {
        deopt
    } else {
        *state
            .label_blocks
            .get(&(inst_id, label.0))
            .unwrap_or(&deopt)
    }
}

fn rec_source_ip(rec: &RecursionCtx, idx: usize, source_ips: Option<&[usize]>) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(rec.base_ip + idx)
}

fn rec_source_ip_after(rec: &RecursionCtx, idx: usize, source_ips: Option<&[usize]>) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| rec_source_ip(rec, idx, source_ips) + 1)
}

// ---------------------------------------------------------------------------
// Y-register operand detection (Fix 1)
// ---------------------------------------------------------------------------

/// Returns true if `op` is a Y-register.
fn is_y_reg(op: &Operand) -> bool {
    matches!(op, Operand::Register(Register::Y(_)))
}

/// Returns true if `reg` is a Y-register.
fn reg_is_y(reg: Register) -> bool {
    matches!(reg, Register::Y(_))
}

/// Returns `Some(name)` if the instruction is unsupported at Tier 1.
///
/// Unsupported at Tier 1 means one of:
/// - The opcode family is structurally outside Tier 1 scope (Call, PutList, etc.).
/// - The opcode is in the supported set but carries a Y-register in a position
///   where Tier 1 codegen cannot handle it correctly (comparison source, BIF
///   argument, or Swap operand). These produce silent wrong results without the
///   deopt guard -- see Fix 1 in the C1 fix-pass.
fn unsupported_name(instr: &Instruction, bif_table: &BifTable) -> Option<&'static str> {
    match instr {
        // --- Trim: REJECTED (latent Y-renumbering divergence) ---
        // The interpreter's `op_trim` LOWERS `y_top` by N, renumbering old
        // Y(N..) as the new Y(0..). The JIT lowered `Trim` as a no-op (it never
        // touches `y_len`), so in any region that Trims and then accesses a
        // Y register (a `Move` to/from Y, a Y-sourced BIF operand) every
        // subsequent native Y index is off by N -- silently wrong values, a
        // BEAM-compat divergence. No shipped shim models the renumbering, so
        // the sound admission is rejection: a trimming function stays
        // interpreter-only. (`recursion_admit` already rejects Trim for the
        // same reason; this closes the LEAF/inline path.) Found during the
        // recursion-unwind Y-depth work, 2026-07-02.
        Instruction::Trim { .. } => Some("Trim-y-renumber"),

        // Supported at Tier 1 with no Y-register restrictions:
        Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::FuncInfo { .. }
        | Instruction::Return
        | Instruction::Move { .. }     // emit_move handles all Y-reg combos
        | Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. }
        | Instruction::InitYregs { .. }
        | Instruction::TestHeap { .. } => None,

        // --- GcBif2 / Bif2 / GcBif1 / Bif1: Y-register SOURCE operands are
        // supported (`materialize_two`/`materialize_one` spill a Y source into a
        // scratch X slot via `move_y_x` immediately before the shim reads it, so
        // a Y-frame arithmetic op -- e.g. fib's `+` reading a saved operand from
        // Y -- compiles). The Tier-2 fixnum fast path still classifies a Y operand
        // as non-specialisable (`classify_fixnum_operand` returns `None`), so it
        // routes through this generic materialise path. Only the pdict BIFs stay
        // rejected: they are served by the interpreter's pdict intercept (the
        // shim would reach the misroute stub). ---
        Instruction::GcBif2 { bif, .. } | Instruction::Bif2 { bif, .. } => {
            if bif_table.is_pdict_bif(*bif) {
                Some("Bif2-pdict")
            } else if bif_table.bif_may_trap(*bif) {
                // #208: a trapping BIF must stay interpreter-only -- a JIT shim
                // cannot suspend/resume the process across the C ABI. Keeps the
                // region on the interpreter, whose trap machinery handles it.
                Some("Bif2-trap")
            } else {
                None
            }
        }
        Instruction::GcBif1 { bif, .. } | Instruction::Bif1 { bif, .. } => {
            if bif_table.is_pdict_bif(*bif) {
                Some("Bif1-pdict")
            } else if bif_table.bif_may_trap(*bif) {
                Some("Bif1-trap")
            } else {
                None
            }
        }

        // --- IsEqExact: deopt if either operand is a Y-register ---
        Instruction::IsEqExact { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsEqExact-YRegA")
            } else if is_y_reg(b) {
                Some("IsEqExact-YRegB")
            } else {
                None
            }
        }

        // --- IsGe: deopt if either operand is a Y-register ---
        Instruction::IsGe { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsGe-YRegA")
            } else if is_y_reg(b) {
                Some("IsGe-YRegB")
            } else {
                None
            }
        }

        // --- IsLt: deopt if either operand is a Y-register ---
        Instruction::IsLt { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsLt-YRegA")
            } else if is_y_reg(b) {
                Some("IsLt-YRegB")
            } else {
                None
            }
        }

        // --- IsInteger: deopt if src is a Y-register ---
        Instruction::IsInteger { src, .. } => {
            if is_y_reg(src) { Some("IsInteger-YReg") } else { None }
        }

        // --- IsAtom: deopt if src is a Y-register ---
        Instruction::IsAtom { src, .. } => {
            if is_y_reg(src) { Some("IsAtom-YReg") } else { None }
        }

        // --- Single-operand type-test cohort: supported at Tier 1 with an
        // X-register or literal source; deopt if src is a Y-register (same
        // restriction as IsInteger/IsAtom -- the shim receives an X-register
        // index or a material-backed literal encoding, never a Y slot). ---
        Instruction::IsPid { src, .. } => {
            if is_y_reg(src) { Some("IsPid-YReg") } else { None }
        }
        Instruction::IsList { src, .. } => {
            if is_y_reg(src) { Some("IsList-YReg") } else { None }
        }
        Instruction::IsNil { src, .. } => {
            if is_y_reg(src) { Some("IsNil-YReg") } else { None }
        }
        Instruction::IsNonemptyList { src, .. } => {
            if is_y_reg(src) {
                Some("IsNonemptyList-YReg")
            } else {
                None
            }
        }
        // W3b: is_tuple admits a Y-register src (a Y-saved tuple guard-tested
        // after a call -- the `keywalk` shape). `shim_is_tuple` decodes a Y
        // slot via `decode_operand`; the lowering encodes with
        // `encode_process_operand`. This is the type-test analog of the W3a
        // get_tuple_element Y-src admission, and pairs with test_arity below.
        Instruction::IsTuple { .. } => None,
        Instruction::IsMap { src, .. } => {
            if is_y_reg(src) { Some("IsMap-YReg") } else { None }
        }
        Instruction::IsFloat { src, .. } => {
            if is_y_reg(src) { Some("IsFloat-YReg") } else { None }
        }
        Instruction::IsNumber { src, .. } => {
            if is_y_reg(src) { Some("IsNumber-YReg") } else { None }
        }
        Instruction::IsBinary { src, .. } => {
            if is_y_reg(src) { Some("IsBinary-YReg") } else { None }
        }
        Instruction::IsReference { src, .. } => {
            if is_y_reg(src) {
                Some("IsReference-YReg")
            } else {
                None
            }
        }
        Instruction::IsPort { src, .. } => {
            if is_y_reg(src) { Some("IsPort-YReg") } else { None }
        }
        Instruction::IsFunction { src, .. } => {
            if is_y_reg(src) {
                Some("IsFunction-YReg")
            } else {
                None
            }
        }
        Instruction::IsBoolean { src, .. } => {
            if is_y_reg(src) { Some("IsBoolean-YReg") } else { None }
        }
        Instruction::IsBitstring { src, .. } => {
            if is_y_reg(src) {
                Some("IsBitstring-YReg")
            } else {
                None
            }
        }
        // is_function2 carries TWO operands; deopt if either is a Y-register
        // (the shim decodes both via the X-reg/literal operand encoding).
        Instruction::IsFunction2 { src, arity, .. } => {
            if is_y_reg(src) || is_y_reg(arity) {
                Some("IsFunction2-YReg")
            } else {
                None
            }
        }
        // test_arity: the arity is a literal `u32` field, so only `src` can be a
        // Y-register. W3b admits the Y-register src (the `keywalk` shape's
        // post-call `test_arity {y}`, paired with is_tuple above), the same
        // shim-decode-via-`decode_operand` mechanic as the type-test cohort.
        Instruction::TestArity { .. } => None,
        // Read-only data access (S1a): supported with X-register src + dst; deopt
        // if any operand is a Y-register (the shims read/write X-registers via the
        // operand encoding, never a Y slot).
        // W3: get_tuple_element admits a Y-register src AND a Y-register dst (the
        // shim-spill mechanic in the lowering handles both), doubling the
        // recursion-mode corpus (dict/ordsets/beam_ssa tuple-destructuring
        // recursions). A literal src is fine too (`decode_operand` reads it).
        Instruction::GetTupleElement { .. } => None,
        Instruction::GetHd { src, dst } | Instruction::GetTl { src, dst } => {
            if is_y_reg(src) || reg_is_y(*dst) {
                Some("GetHdTl-YReg")
            } else {
                None
            }
        }
        // get_list: a Y-register DESTINATION (hd/tl) is supported -- the shim
        // routes each write to X or Y by a packed per-field flag (the saved-head
        // cons pattern, e.g. sieve's `get_list {x,0},{y,0},{x,0}`). A Y-register
        // SOURCE stays rejected: `encode_cmp_operand` cannot address a Y source.
        Instruction::GetList { src, .. } => {
            if is_y_reg(src) { Some("GetList-YRegSrc") } else { None }
        }
        // put_list allocates (S1b); a Y-register SOURCE (head/tail) is supported
        // via `encode_process_operand` + the shim's `decode_operand` (the
        // saved-head cons pattern, e.g. sieve's `put_list {y,0},{x,0},{x,0}`). A
        // Y-register DEST stays rejected (the shim writes X dst by raw index).
        Instruction::PutList { dst, .. } => {
            if reg_is_y(*dst) { Some("PutList-YRegDst") } else { None }
        }
        // put_tuple allocates (S1b); W3 admits a Y-register dst AND Y-register
        // elements (the shim-spill mechanic in the lowering handles both -- the
        // tuple analog of put_list's saved-source widening).
        Instruction::PutTuple { .. } => None,
        // put_map_assoc / put_map_exact: deopt if src, dst, or any key/value is a
        // Y-register (the shim reads/writes X-registers via the operand encoding).
        Instruction::PutMapAssoc { src, dst, pairs, .. }
        | Instruction::PutMapExact { src, dst, pairs, .. } => {
            if is_y_reg(src) || reg_is_y(*dst) || pairs.iter().any(|(k, v)| is_y_reg(k) || is_y_reg(v))
            {
                Some("PutMap-YReg")
            } else {
                None
            }
        }
        // Native-record READ / type-test opcodes (OTP 29 typed records):
        // SUPPORTED. Each lowers to a shim that reads the record instance via the
        // interpreter's own `dreamvm-term` accessors, so JIT == interp (the
        // read-only oracle). Deopt only when a runtime term / dst operand is a
        // Y-register (the shims read/write X-registers or material-backed literals, never a
        // Y slot); the atom-literal operands (module/name/scope/field/id) are
        // compile-time literals and encode as typed material references, but a Y there is
        // deopted defensively.
        Instruction::IsAnyNativeRecord { src, .. } => {
            if is_y_reg(src) {
                Some("IsAnyNativeRecord-YReg")
            } else {
                None
            }
        }
        Instruction::IsNativeRecord {
            rec, module, name, ..
        } => {
            if is_y_reg(rec) || is_y_reg(module) || is_y_reg(name) {
                Some("IsNativeRecord-YReg")
            } else {
                None
            }
        }
        Instruction::GetRecordElements { rec, elements, .. } => {
            if is_y_reg(rec) || elements.iter().any(|(f, d)| is_y_reg(f) || reg_is_y(*d)) {
                Some("GetRecordElements-YReg")
            } else {
                None
            }
        }
        Instruction::IsRecordAccessible { rec, scope, .. } => {
            if is_y_reg(rec) || is_y_reg(scope) {
                Some("IsRecordAccessible-YReg")
            } else {
                None
            }
        }
        Instruction::GetRecordField {
            rec, id, field, dst, ..
        } => {
            if is_y_reg(rec) || is_y_reg(id) || is_y_reg(field) || reg_is_y(*dst) {
                Some("GetRecordField-YReg")
            } else {
                None
            }
        }
        // `put_record` (opcode 189) CONSTRUCTS a record: it allocates a native
        // record (GC-safe for the same slot-boundary reason as `put_tuple`) and
        // reuses the interpreter's OWN construction core, so a record-CONSTRUCTING
        // function now JIT-compiles. Deopt only when a runtime term / dst operand
        // is a Y-register (the shim reads/writes X-registers or material-backed literals,
        // never a Y slot); the atom-literal id/field operands encode as typed
        // material references, but a Y there is deopted defensively.
        Instruction::PutRecord {
            id, src, dst, updates, ..
        } => {
            if is_y_reg(id)
                || is_y_reg(src)
                || reg_is_y(*dst)
                || updates.iter().any(|(f, v)| is_y_reg(f) || is_y_reg(v))
            {
                Some("PutRecord-YReg")
            } else {
                None
            }
        }
        Instruction::IsTaggedTuple { src, .. } => {
            if is_y_reg(src) {
                Some("IsTaggedTuple-YReg")
            } else {
                None
            }
        }
        // get_map_elements: deopt if the src, any key, or any dst is a Y-register
        // (the shim reads/writes X-registers via the operand encoding).
        Instruction::GetMapElements { src, pairs, .. } => {
            if is_y_reg(src) || pairs.iter().any(|(k, d)| is_y_reg(k) || reg_is_y(*d)) {
                Some("GetMapElements-YReg")
            } else {
                None
            }
        }
        // has_map_fields: a guard; deopt if the src or any key is a Y-register.
        Instruction::HasMapFields { src, keys, .. } => {
            if is_y_reg(src) || keys.iter().any(is_y_reg) {
                Some("HasMapFields-YReg")
            } else {
                None
            }
        }

        // --- SelectVal / SelectTupleArity: deopt if src is a Y-register ---
        Instruction::SelectVal { src, .. } => {
            if is_y_reg(src) { Some("SelectVal-YReg") } else { None }
        }
        Instruction::SelectTupleArity { src, .. } => {
            if is_y_reg(src) {
                Some("SelectTupleArity-YReg")
            } else {
                None
            }
        }

        // --- Swap: SUPPORTED for all X/Y operand combos (W3). ---
        // The codegen routes a Y operand through two scratch X slots + the move
        // shims (there is no move_y_y, so Y<->Y goes via scratch).
        Instruction::Swap { .. } => None,

        // Unsupported: deopt to interpreter.
        Instruction::Call { .. } => Some("Call"),
        Instruction::CallOnly { .. } => Some("CallOnly"),
        instr if is_static_append_call_ext(instr) => None,
        // W3b: a never-returning call-out to erlang:error/1 / nif_error/1 is
        // admitted -- it lowers to a jump to the deopt/unwind block (interpreter
        // re-runs and raises). See `is_never_returning_error_call`.
        instr if is_never_returning_error_call(instr) => None,
        Instruction::CallExt { .. } => Some("CallExt"),
        Instruction::CallExtOnly { .. } => Some("CallExtOnly"),
        Instruction::Send => Some("Send"),
        Instruction::LoopRec { .. } => Some("LoopRec"),
        Instruction::LoopRecEnd { .. } => Some("LoopRecEnd"),
        Instruction::RemoveMessage => Some("RemoveMessage"),
        Instruction::Wait { .. } => Some("Wait"),
        Instruction::WaitTimeout { .. } => Some("WaitTimeout"),
        Instruction::Timeout => Some("Timeout"),
        Instruction::MakeFun3(..) => Some("MakeFun3"),
        Instruction::CallFun { .. } => Some("CallFun"),
        Instruction::CallFun2 { .. } => Some("CallFun2"),
        Instruction::CallFunLast { .. } => Some("CallFunLast"),
        Instruction::CallFun2Last { .. } => Some("CallFun2Last"),
        Instruction::Apply { .. } => Some("Apply"),
        Instruction::ApplyLast { .. } => Some("ApplyLast"),
        Instruction::UpdateRecord { .. } => Some("UpdateRecord"),
        Instruction::Catch { .. } => Some("Catch"),
        Instruction::CatchEnd { .. } => Some("CatchEnd"),
        Instruction::Try { .. } => Some("Try"),
        Instruction::TryCase { .. } => Some("TryCase"),
        Instruction::TryEnd { .. } => Some("TryEnd"),
        Instruction::Raise { .. } => Some("Raise"),
        Instruction::Jump { .. } => Some("Jump"),
        Instruction::CaseEnd { .. } => Some("CaseEnd"),
        Instruction::BadRecord { .. } => Some("BadRecord"),
        // --- Bit-syntax match (bs_start_match3/4 + bs_match): SUPPORTED. ---
        // The context box lives in a frame register (rootset); `shim_bs_start_match`
        // seeds/resumes it and `shim_bs_match` advances it in place via the
        // interpreter's own `run_bs_match_commands` core, so a native bit-syntax
        // field walk (`<<F:32, Rest/binary>>`) decodes byte-identically with zero
        // per-opcode interpreter dispatch. The subject/context is always a register
        // in valid BEAM (`ctx_register`); deopt a literal defensively. Register
        // src/dst/ctx operands (X or Y) and every command variant are handled by
        // the shims (`decode_operand`/`write_reg_enc`/`apply_bs_writes` all route
        // X and Y). The standalone `bs_get_binary2` (register-sized / all-remaining
        // sub-binary) is ALSO admitted: `shim_bs_get_binary2` mirrors the
        // interpreter's `get_binary2`, so a length-prefixed walk
        // (`<<Len:8, Chunk:Len/binary, Rest/binary>>`) runs native. The
        // subject/context is always a register in valid BEAM; a literal is
        // deopted defensively. The standalone `bs_get_tail` stays rejected: it
        // only ever appears alongside `bs_get_position` / `bs_set_position`
        // (the position-save/restore of a failable sub-byte clause), which are
        // not yet admitted, so admitting it alone would be unreachable -- it
        // needs that trio as a bundle (a separate increment).
        Instruction::BsStartMatch3 { src, .. } | Instruction::BsStartMatch4 { src, .. } => {
            if matches!(src, Operand::Literal(_)) {
                Some("BsStartMatch-LitSrc")
            } else {
                None
            }
        }
        Instruction::BsMatch { ctx, .. } => {
            if matches!(ctx, Operand::Literal(_)) {
                Some("BsMatch-LitCtx")
            } else {
                None
            }
        }
        Instruction::BsGetBinary2 { ms, .. } => {
            if matches!(ms, Operand::Literal(_)) {
                Some("BsGetBinary2-LitMs")
            } else {
                None
            }
        }
        Instruction::BsGetTail { .. } => Some("BsGetTail"),
        Instruction::RecvMarkerReserve { .. } => Some("RecvMarkerReserve"),
        Instruction::RecvMarkerBind { .. } => Some("RecvMarkerBind"),
        Instruction::RecvMarkerClear { .. } => Some("RecvMarkerClear"),
        Instruction::RecvMarkerUse { .. } => Some("RecvMarkerUse"),
        Instruction::Bif0 { .. } => Some("Bif0"),

        // Any IR variant not explicitly enumerated above is unsupported
        // at Tier 1 and deopts to the interpreter. Keeping a wildcard arm
        // means the JIT compiles cleanly when new IR variants land in
        // other chunks (G1's TryCaseEnd / IfEnd / HasMapFields, additional
        // type-test opcodes, etc.) without forcing a JIT update in lockstep.
        _ => Some("OtherUnsupported"),
    }
}

// ---------------------------------------------------------------------------
// Public execution entry point
// ---------------------------------------------------------------------------

/// Insert a freshly-compiled function under its key. If it is a MUTUAL-recursion
/// entry (`recursive` with batch-compiled siblings in `_native_callees`), drain
/// each sibling into its OWN cache entry FIRST: each member selects its own
/// context in the shared binding group, so an independent entry per member keeps
/// the group alive while any member's code can run and makes a direct call to a sibling find
/// compiled code (no recompile / no `jit_*` name collision), and -- via the
/// shared `scc_group` on every entry -- lets the hook remove the whole set
/// atomically on demotion. A non-recursion S3d entry keeps owning its native
/// callees (they are inline helpers, not independently-dispatched functions), so
/// the drain is gated on `recursive`.
///
/// CRITICAL: a recursion entry's `_native_callees` mixes TWO kinds of owned
/// callee -- the SCC SIBLINGS (drained above) AND the non-member CALL-OUTS
/// (`plan_recursion_call_outs`: e.g. `t_atom`/`t_integer`, appended in
/// `compile_function_with_ext_inner`). A call-out is reached ONLY via a baked
/// `FuncId` from this SCC's body, never by cache lookup, so it must NOT be
/// drained under its `(module, name, arity)` key: a DIFFERENT SCC that shares the
/// same call-out target compiles its OWN copy (distinct code + exact binding)
/// under that same key, and the later `insert` would DROP the earlier copy while
/// the earlier SCC's native code still loads that copy's runtime material through
/// its exact callee context -- dropping the binding would be a use-after-free
/// (observed as dialyzer `erl_types` `#c{}` corruption). So
/// drain only true SCC members and keep the call-outs owned by the entry, which
/// the cache retains for exactly as long as this SCC's code can run.
fn insert_compiled_with_siblings(
    cache: &mut JitCache,
    module: &DreamModule,
    function: &AtomIndex,
    arity: u32,
    mut compiled: CompiledFunction,
) {
    debug_assert!(
        !compiled.ext_callable || !compiled.has_ext_calls,
        "an ext_callable body must be context-independent and cannot consume its caller's binding"
    );
    if compiled.recursive {
        let members = compiled.scc_group.clone();
        let is_member =
            |name: &AtomIndex, ar: u32| members.iter().any(|(mn, ma)| mn == name && *ma == ar);
        let mut retained_callouts = Vec::new();
        for callee in std::mem::take(&mut compiled._native_callees) {
            if is_member(&callee.name, callee.arity) {
                let k = cache_key(module, &callee.name, callee.arity);
                cache.compiled.insert(k, callee);
            } else {
                retained_callouts.push(callee);
            }
        }
        compiled._native_callees = retained_callouts;
    }
    cache
        .compiled
        .insert(cache_key(module, function, arity), compiled);
    JIT_CACHE_INSERTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Run a function through the JIT cache, falling back to the interpreter
/// if the function is not compiled or not compilable.
///
/// When the `unsafe-jit` feature is enabled, compiled functions are executed
/// natively. Without the feature, compilation is attempted (to validate
/// correctness) but execution always falls back to the interpreter.
///
/// # Errors
///
/// Returns the interpreter's `InterpError` when the fallback interpreter run
/// fails. Compilation failures never surface here: they are recorded as
/// interpreter-only in the cache and the function runs interpreted.
pub fn run_or_interpret(
    cache: &mut JitCache,
    compiler: &mut JitCompiler,
    module: &DreamModule,
    function: AtomIndex,
    arity: u32,
    args: &[Term],
    bif_table: &BifTable,
) -> Result<Term, InterpError> {
    let key = cache_key(module, &function, arity);
    match cache.lookup(&key) {
        JitCacheLookup::Compiled(_) => {}
        JitCacheLookup::InterpreterOnly => return call_function(module, function, args, bif_table),
        JitCacheLookup::Unknown => {
            match compiler.compile_function(module, function.clone(), arity) {
                Ok(compiled) => {
                    insert_compiled_with_siblings(cache, module, &function, arity, compiled);
                }
                Err(_) => {
                    cache.mark_interpreter_only(module, &function, arity);
                    return call_function(module, function, args, bif_table);
                }
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    {
        // Get the code pointer without holding a borrow into the cache.
        if let Some((code_ptr, process_aware)) = cache
            .compiled
            .get(&key)
            .map(|c| (c.code_ptr, c.process_aware))
        {
            if process_aware {
                return call_function(module, function, args, bif_table);
            }
            // Standalone entry (no live process): `execute_jit` now runs over a
            // caller-owned X bank, so allocate one here, seed the args, and run.
            // (The LIVE seam reuses the process bank -- that is the frame-reuse
            // win; this path is for tests/benches and pays the alloc.)
            let mut x_regs: Vec<Term> = vec![Term::nil(); X_REG_COUNT];
            for (i, arg) in args.iter().enumerate().take(X_REG_COUNT) {
                x_regs[i] = arg.clone();
            }
            // No scheduler here to re-dispatch a yield, so drive the loop to
            // completion ourselves: on `Yielded` (a self-tail loop that spent its
            // slot budget), the loop state is live in `x_regs`, so reset the budget
            // and re-enter -- re-reading `x_regs` resumes the loop -- exactly what
            // the scheduler does across slots. Terminates when the base case returns
            // `Ran`. `SLOT_BUDGET` matches the interpreter's per-slot reduction cap.
            const SLOT_BUDGET: i32 = 4000;
            loop {
                let mut fcalls: i32 = SLOT_BUDGET;
                match execute_jit(
                    code_ptr,
                    function.clone(),
                    arity,
                    module,
                    // Standalone entry: no shared process Arc, so the deopt
                    // re-run keeps the deep-clone path (cold).
                    None,
                    &mut x_regs,
                    bif_table,
                    &mut fcalls,
                    // Standalone path: `compile_function` uses an empty ext view,
                    // so a cross-module caller never compiles here -- no reinterpret.
                    false,
                    true,
                    None,
                    None,
                ) {
                    LeafJitOutcome::Ran(r) => return r,
                    LeafJitOutcome::Yielded => continue,
                    // A recursion-mode region unwound (budget/burst spent) or took
                    // the never-taken BAIL. Standalone there is no scheduler stack
                    // to reconstruct into, so re-run the whole function in the
                    // interpreter from the original args -- sound because a
                    // recursion region is pure, and this is a test/bench-only path
                    // (the live seam reconstructs + resumes instead).
                    _ => return call_function(module, function.clone(), args, bif_table),
                }
            }
        }
    }

    call_function(module, function, args, bif_table)
}

/// A live [`dreamvm_interp::LeafJitHook`] backed by Cranelift.
///
/// Holds this scheduler thread's `JitCache` and `JitCompiler` behind interior
/// mutability (the trait takes `&self`; a dispatcher borrows the hook shared).
/// Per-thread and never shared across threads, so the non-`Send` `JitCompiler`
/// (it owns a `JITModule`) is sound here.
#[cfg(feature = "unsafe-jit")]
pub struct CraneliftLeafJit {
    cache: std::cell::RefCell<JitCache>,
    compiler: std::cell::RefCell<JitCompiler>,
    static_catalog: StaticArtifactCatalog,
    static_entries: std::cell::RefCell<HashMap<CacheKey, StaticBoundEntry>>,
    static_fallbacks: std::cell::RefCell<HashMap<CacheKey, StaticEntryFallback>>,
    /// Per-generation call counter feeding the hotness gate: a leaf is compiled only
    /// once it has been called [`JIT_HOTNESS_THRESHOLD`] times, so a one-shot /
    /// cold leaf runs in the interpreter and never pays Cranelift compile time.
    call_counts: std::cell::RefCell<HashMap<CacheKey, u32>>,
    /// Per-generation runtime-deopt counter feeding the DEOPT BACKSTOP: a compiled leaf
    /// that keeps deopting at runtime (a type-specialization miss it can never
    /// satisfy -- e.g. a leaf whose arithmetic operands are always floats/bignums,
    /// so the fixnum fast path guard-misses every call) is demoted to
    /// `interpreter_only` after [`JIT_DEOPT_DEMOTE_THRESHOLD`] deopts, so it stops
    /// paying the wasted native entry + guard + deopt on every call and just runs
    /// in the interpreter. Sound: the interpreter is always a correct executor.
    deopt_counts: std::cell::RefCell<HashMap<CacheKey, u32>>,
    /// VM epoch retained by every cache generation whose generated guards embed
    /// its atomic address. A scheduler thread normally serves one VM. If a test
    /// or recreated runtime reuses the thread, an identity change clears the
    /// cache before the old handle is released.
    epoch: std::cell::RefCell<Option<(Arc<dreamvm_interp::CodeLoadEpoch>, u64)>>,
}

#[cfg(feature = "unsafe-jit")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaticEntryInstall {
    Absent,
    NonNative(StaticEntryFallback),
    Installed,
    EpochChanged,
}

/// Calls before a leaf is JIT-compiled (the tiered "compile-on-Nth" threshold).
/// Low enough that a hot loop's leaf warms up in a handful of iterations, high
/// enough that a function called once or twice is never compiled.
#[cfg(feature = "unsafe-jit")]
const JIT_HOTNESS_THRESHOLD: u32 = 8;

/// Runtime deopts before a compiled leaf is demoted to `interpreter_only` (the
/// deopt backstop). A few deopts are tolerated (a mostly-fixnum leaf that hits an
/// occasional float is still a net win); a leaf that ALWAYS deopts is a net loss
/// (wasted native entry every call) and is better off interpreted.
#[cfg(feature = "unsafe-jit")]
const JIT_DEOPT_DEMOTE_THRESHOLD: u32 = 16;

/// Default reductions a recursion-mode region may run natively before it MUST
/// unwind (Shape-1 burst clamp). Bounds the native machine-stack depth (each
/// self-call charges >= 1 reduction, so depth <= burst) AND the work per native
/// entry, with zero per-call cost. Env-overridable via `DREAM_JIT_RECURSION_BURST`
/// for the perf lab; unset falls back to this. `fib(35)` (depth <= 35) unwinds a
/// <=35-frame chain roughly every burst -- amortised noise.
///
/// 4096 (>= the scheduler SLOT_BUDGET of 4000) by a measured sweep
/// (fib(32), quiet box, 7-round interleaved): 512 -> 336ms, 2048 -> 280,
/// 8192 -> 268, 32768 -> 264. The effective burst is `min(fcalls, THIS)`, and
/// `fcalls <= 4000` per slot -- so 8192 and 32768 converge (both clamp to the
/// slot budget = ONE unwind cycle per slot) while 2048 forces TWO cycles per
/// fresh slot. 4096 buys the one-cycle-per-slot behaviour with the tightest
/// stack bound that achieves it (worst-case iter_cost=1 recursion: <= 4096
/// native frames, ~400KB of the 2MB worker stack; typical bodies charge
/// several reductions per call, so real depth is a fraction of that).
const JIT_RECURSION_BURST: i32 = 4096;

/// The effective recursion burst (see [`JIT_RECURSION_BURST`]). Read once.
#[cfg(feature = "unsafe-jit")]
fn jit_recursion_burst() -> i32 {
    use std::sync::OnceLock;
    static BURST: OnceLock<i32> = OnceLock::new();
    *BURST.get_or_init(|| {
        std::env::var("DREAM_JIT_RECURSION_BURST")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&v| v > 0)
            .unwrap_or(JIT_RECURSION_BURST)
    })
}

/// Native machine-stack headroom (bytes) below which the leaf-JIT re-entry
/// refuses to run native code and defers the callee to the interpreter.
///
/// The [`JIT_RECURSION_BURST`] clamp bounds machine-stack depth only for
/// FUSED-recursion regions (their self-calls are native `FuncId` calls that each
/// charge at least 1 reduction, so depth stays within the burst). A
/// body-recursive function whose self-call is NOT a fused shape -- e.g.
/// `sieve/1`'s `[P | sieve([X || X <- Rest, ...])]`, where the recursive result
/// is consed -- is lowered as a generic `call_function` call-out instead. Each
/// such BEAM level is an `execute_jit -> call_function -> dispatch_loop ->
/// run_slot -> try_jit_local_leaf -> execute_jit` bounce (~6 KiB of native
/// frames) with NO burst clamp, so deep recursion (`sieve:run/1` at N around
/// 9500 and up) overflows the thread stack -- a crash on valid input that
/// `resilience.md` rules out.
///
/// The interpreter drives the same recursion iteratively over its
/// heap-allocated `call_stack` (the BEAM Y-stack) with zero machine-stack
/// growth, exactly as C BEAM does. So when headroom drops below this bound the
/// hook returns `LeafJitOutcome::NotCompiled` and `op_call` falls through to the
/// interpreter, which carries the deep tail on the heap. The condition is
/// TRANSIENT -- as the recursion unwinds, headroom returns and the JIT
/// re-engages -- so `NotCompiled` (ask again), not `InterpreterOnly` (never
/// ask again), is the correct outcome.
///
/// 512 KiB covers one more bounce level plus any BIF / GC / deopt frames an
/// admitted native run may push before the next guard, with margin. This byte
/// check is the PRECISE-where-available signal but NOT the primary one:
/// `stacker::remaining_stack()` misreports on the process main thread (returns a
/// large value even as the stack fills), so on the `dreamvm run` main thread it
/// never fires. The [`native_jit_bounce_depth`] counter is the reliable primary
/// guard; the byte check is a secondary tightening on threads where
/// `remaining_stack()` is trustworthy (the 16 MiB scheduler worker). See
/// [`native_stack_headroom_low`].
#[cfg(feature = "unsafe-jit")]
const JIT_STACK_RED_ZONE: usize = 512 * 1024;

/// The effective red-zone (see [`JIT_STACK_RED_ZONE`]). Read once. Overridable
/// via `DREAM_JIT_STACK_RED_ZONE` (bytes): the perf lab can raise it to force
/// earlier interpreter fallback, and the overflow regression test sets it to `0`
/// to disable the guard and reproduce the pre-fix crash without a rebuild. `0`
/// makes `native_stack_headroom_low` always false (no `remaining` is `< 0`), so
/// the guard is inert -- the original unbounded-recursion behaviour.
#[cfg(feature = "unsafe-jit")]
fn jit_stack_red_zone() -> usize {
    use std::sync::OnceLock;
    static RED_ZONE: OnceLock<usize> = OnceLock::new();
    *RED_ZONE.get_or_init(|| {
        std::env::var("DREAM_JIT_STACK_RED_ZONE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(JIT_STACK_RED_ZONE)
    })
}

/// Default bounce-depth cap (see [`native_jit_bounce_depth`]). Conservative for
/// the smallest stack DREAM runs on: at the measured ~6 KiB per bounce level a
/// 512-level bounce uses ~3 MiB, leaving >4 MiB of an 8 MiB stack for the
/// interpreter tail + scheduler + BIF/GC frames the deferral falls back onto.
/// Even a fat 12 KiB/level bounce fits (~6 MiB). Env-overridable via
/// `DREAM_JIT_NATIVE_RECURSION_CAP`.
#[cfg(feature = "unsafe-jit")]
const JIT_NATIVE_RECURSION_CAP: u32 = 512;

#[cfg(feature = "unsafe-jit")]
fn jit_native_recursion_cap() -> u32 {
    use std::sync::OnceLock;
    static CAP: OnceLock<u32> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("DREAM_JIT_NATIVE_RECURSION_CAP")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(JIT_NATIVE_RECURSION_CAP)
    })
}

#[cfg(feature = "unsafe-jit")]
thread_local! {
    /// Depth of the `execute_jit -> call_function -> ... -> try_call -> execute_jit`
    /// bounce currently on THIS thread's native stack: incremented by
    /// [`NativeBounceGuard`] around each native run entered through the leaf-JIT
    /// hook, so a nested call-out re-entry sees the enclosing frames. The
    /// reliable half of the stack guard -- see [`native_stack_headroom_low`].
    static NATIVE_JIT_BOUNCE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "unsafe-jit")]
#[inline]
fn native_jit_bounce_depth() -> u32 {
    NATIVE_JIT_BOUNCE_DEPTH.with(std::cell::Cell::get)
}

/// RAII bracket around one native run entered through the leaf-JIT hook: bumps
/// [`NATIVE_JIT_BOUNCE_DEPTH`] on entry and restores it on drop, so the count
/// reflects exactly the native `execute_jit` frames a deeper call-out re-entry
/// would stack on top of.
#[cfg(feature = "unsafe-jit")]
struct NativeBounceGuard;

#[cfg(feature = "unsafe-jit")]
impl NativeBounceGuard {
    #[inline]
    fn enter() -> Self {
        NATIVE_JIT_BOUNCE_DEPTH.with(|d| d.set(d.get() + 1));
        NativeBounceGuard
    }
}

#[cfg(feature = "unsafe-jit")]
impl Drop for NativeBounceGuard {
    #[inline]
    fn drop(&mut self) {
        NATIVE_JIT_BOUNCE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// True when the leaf JIT must NOT recurse further and should defer the callee to
/// the interpreter, which carries the recursion on its heap-allocated `call_stack`
/// with zero machine-stack growth (exactly as C BEAM does).
///
/// Two signals, whichever fires first:
///
/// 1. **Bounce depth** (reliable on ANY thread). `stacker::remaining_stack()`
///    MISREPORTS on the process main thread -- it returns a large "plenty left"
///    value even as the stack fills, so the byte check below never fires on the
///    `dreamvm run` main thread and a deep body-recursive bounce overflows and
///    aborts (observed: `sieve:run/1` at N>=10000). The bounce-depth counter is
///    stack-size-agnostic: it bounds the call-out nesting directly, conservative
///    for the smallest supported (8 MiB) stack, so it holds on the main thread,
///    the 16 MiB worker, and a `ulimit`-clamped container stack alike.
/// 2. **Byte headroom** (precise where available). On threads where
///    `remaining_stack()` is trustworthy the 512 KiB red-zone defers exactly at
///    the limit; `None` (limit unknown) is treated as low, the safe answer.
///
/// `DREAM_JIT_STACK_RED_ZONE=0` makes the WHOLE guard inert (both signals) for
/// the lab and the overflow regression test's failing-first (guard-off) arm.
#[cfg(feature = "unsafe-jit")]
#[inline]
fn native_stack_headroom_low() -> bool {
    let red_zone = jit_stack_red_zone();
    if red_zone == 0 {
        return false;
    }
    native_jit_bounce_depth() >= jit_native_recursion_cap()
        || stacker::remaining_stack().is_none_or(|remaining| remaining < red_zone)
}

/// Fairness backstop for the native-resume batch loops (#25): the maximum
/// number of uninterrupted continuation slots before a mandatory unwind, even
/// when every world-quiet check keeps passing. Mirrors the scheduler-side
/// `dreamvm_sched::run_loop::SAME_PROCESS_CONTINUATION_BURST` so the JIT-side
/// in-region batching and the scheduler-side R2 continuation share one bound.
#[cfg(feature = "unsafe-jit")]
const NATIVE_RESUME_CONTINUATION_BURST: u32 = 512;

/// The FAIR native-resume gate (#25): may a self-tail / recursion region that
/// just spent its reduction budget re-arm `fcalls` and keep running native, or
/// must it unwind to the scheduler? Re-consulted before EVERY refill (never
/// snapshotted), so a timer coming due, a cross-scheduler wake, a code load, or
/// an observability feature turning on breaks the batch within one slot.
///
/// This is the world-quiet gate inverted into the native region as its
/// loop-continuation condition. Its facts are split by reachability (see
/// `docs/perf/runs/native-resume-fair-2026-07-10.md`):
/// - burst cap + red-zone + reload epoch: local to this loop;
/// - ctx-reachable facts (due timers, staged wakes, traps, ports, halt): read
///   through the ctx the interp holds (`fast_resume_ctx_quiet`); a `None` ctx
///   (bench / standalone) never batches;
/// - scheduler-only facts (run queue, cross-scheduler inboxes, host routes,
///   halt drain/cell, observability): read through the installed
///   [`dreamvm_interp::FastResumeProbe`].
#[cfg(feature = "unsafe-jit")]
#[inline]
fn native_resume_world_quiet(
    fast_resume_ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    code_load_epoch: &dreamvm_interp::CodeLoadEpoch,
    continuation_slots: u32,
    epoch0: u64,
) -> bool {
    if continuation_slots >= NATIVE_RESUME_CONTINUATION_BURST {
        return false;
    }
    // Red-zone (constraint 4): never batch when native-stack headroom is low, so
    // a native-resume loop cannot defeat the deep-recursion deopt onto the
    // interpreter's heap stack. The batch loops are flat (constant depth), so
    // this stays satisfied across refills; checked anyway per the constraint.
    if native_stack_headroom_low() {
        return false;
    }
    // Reload (constraint 3): a code load landing between refills bumps this VM's
    // epoch; unwind so the region's stale cache is invalidated on the normal
    // path (where `sync_epoch` re-syncs it).
    if code_load_epoch.load() != epoch0 {
        return false;
    }
    // ctx-reachable facts. A `None` ctx cannot confirm timers/wakes are quiet, so
    // it declines (conservative + correct for non-scheduler callers).
    let Some(ctx) = fast_resume_ctx else {
        return false;
    };
    if !ctx.fast_resume_ctx_quiet() {
        return false;
    }
    // scheduler-only facts (constraints 1/2): run queue empty, inboxes idle, no
    // observer active. `false` when no probe is installed.
    dreamvm_interp::fast_resume_scheduler_quiet()
}

#[cfg(feature = "unsafe-jit")]
fn process_jit_ops_enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("DREAM_JIT_PROCESS_OPS").is_some())
}

#[cfg(feature = "unsafe-jit")]
thread_local! {
    /// Set by [`execute_jit`] to signal whether the just-completed run RE-RAN in
    /// the interpreter (a `JITFRAME_DEOPT` -- a type-specialization miss, or an
    /// exception rebuilt with a faithful stacktrace) rather than completing
    /// natively. The live hook reads it right after `execute_jit` to drive the
    /// deopt backstop. A thread-local (not a return-value change) keeps
    /// `execute_jit`'s signature -- and its other caller, `run_or_interpret` --
    /// untouched. Only meaningful immediately after an `execute_jit` call.
    static LAST_RUN_DEOPTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Set by [`execute_jit`] when a recursion-mode region took the defensive
    /// `JITFRAME_BAIL` path (an end-of-function fall-through that should be
    /// unreachable). The hook reads it right after `execute_jit`: it marks the
    /// function `interpreter_only` FIRST (so a re-entrant `op_call` cannot loop
    /// back into the JIT) and then re-runs from the saved args in the
    /// interpreter. Only meaningful immediately after an `execute_jit` call.
    static LAST_RUN_BAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "unsafe-jit")]
impl CraneliftLeafJit {
    /// Build this thread's hook. `None` if Cranelift cannot initialise.
    fn new() -> Option<Self> {
        let bif_table = Arc::new(BifTable::new());
        let static_catalog = StaticArtifactCatalog::reconcile(linked_static_artifacts()).ok()?;
        let compiler = JitCompiler::new(bif_table).ok()?;
        Some(Self {
            cache: std::cell::RefCell::new(JitCache::new()),
            compiler: std::cell::RefCell::new(compiler),
            static_catalog,
            static_entries: std::cell::RefCell::new(HashMap::new()),
            static_fallbacks: std::cell::RefCell::new(HashMap::new()),
            call_counts: std::cell::RefCell::new(HashMap::new()),
            deopt_counts: std::cell::RefCell::new(HashMap::new()),
            epoch: std::cell::RefCell::new(None),
        })
    }

    /// Drop the whole compiled cache when a code load has landed since it was
    /// last synced (P0 hot-reload invalidation). Generated callers and dispatch
    /// state are bound to one observed epoch, so an epoch move retires that
    /// generation as a unit. Exact cache keys then allow surviving old frames and
    /// current calls to warm independently under the new epoch.
    ///
    /// Whole-cache clear rather than per-module: the VM epoch does not name
    /// WHICH module changed, and code loads are rare, so recompiling hot leaves
    /// after one is cheap insurance against a wrong answer. The hotness / deopt
    /// counters are reset too so a reloaded function re-warms cleanly and a leaf
    /// that was `interpreter_only` under the old code is re-evaluated against the
    /// new. Called at the top of [`Self::try_call`], before any cache borrow, so
    /// there is no borrow conflict.
    ///
    /// The `code_load_epoch` read is Acquire and the bump is Release, so
    /// observing the new epoch here means the new module-table snapshot is also
    /// visible for current-code dispatch publication. An old frame may still
    /// compile its exact old body, but it cannot publish that body as current.
    fn sync_epoch(&self, epoch: &Arc<dreamvm_interp::CodeLoadEpoch>) {
        let current = epoch.load();
        let synced = self
            .epoch
            .borrow()
            .as_ref()
            .is_some_and(|(owner, observed)| Arc::ptr_eq(owner, epoch) && *observed == current);
        if !synced {
            let mut cache = self.cache.borrow_mut();
            cache.clear();
            // Advance every (persistent) dispatch slot to the new code
            // generation; `clear` already returned them to the trampoline.
            cache.dispatch.reset_all(current);
            drop(cache);
            self.static_entries.borrow_mut().clear();
            self.static_fallbacks.borrow_mut().clear();
            self.call_counts.borrow_mut().clear();
            self.deopt_counts.borrow_mut().clear();
            *self.epoch.borrow_mut() = Some((Arc::clone(epoch), current));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn install_static_entry(
        &self,
        module: &DreamModule,
        current: Option<&DreamModule>,
        func: &AtomIndex,
        arity: u32,
        bif_table: &BifTable,
        epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
    ) -> StaticEntryInstall {
        let Some(generation) = self
            .epoch
            .borrow()
            .as_ref()
            .filter(|(owner, _)| Arc::ptr_eq(owner, epoch))
            .map(|(_, generation)| *generation)
        else {
            return StaticEntryInstall::EpochChanged;
        };
        let graph = match self.static_catalog.bind_entry(
            module,
            current,
            func,
            arity,
            bif_table,
            Arc::clone(epoch),
        ) {
            StaticEntryAdmission::Absent => return StaticEntryInstall::Absent,
            StaticEntryAdmission::NonNative(reason) => {
                return StaticEntryInstall::NonNative(reason);
            }
            StaticEntryAdmission::Bound(graph) => graph,
        };

        // Binding materializes the complete recursive context closure. A code
        // transition during that work invalidates the current-module snapshot,
        // so discard the unpublished graph and retry under the next epoch.
        if epoch.load() != generation {
            self.sync_epoch(epoch);
            return StaticEntryInstall::EpochChanged;
        }

        for entry in graph.into_entries() {
            let entry_key = cache_key(module, entry.function(), entry.arity());
            if entry.ext_callable() {
                self.cache.borrow_mut().dispatch.install_target(
                    &entry_key.mfa(),
                    entry.target(),
                    generation,
                );
            }
            self.static_entries.borrow_mut().insert(entry_key, entry);
        }

        // A transition may race the short publication loop. Retire the whole
        // graph and any dispatch targets before native text can be selected.
        if epoch.load() != generation {
            self.sync_epoch(epoch);
            return StaticEntryInstall::EpochChanged;
        }
        StaticEntryInstall::Installed
    }

    fn demote_entry_set(
        &self,
        module: &DreamModule,
        func: &AtomIndex,
        arity: u32,
        scc_group: &[(AtomIndex, u32)],
    ) {
        let root = cache_key(module, func, arity);
        let static_publication = self.static_entries.borrow().contains_key(&root);
        if static_publication {
            let mut entries = self.static_entries.borrow_mut();
            let mut fallbacks = self.static_fallbacks.borrow_mut();
            let cache = self.cache.borrow_mut();
            let mut retire = |name: &AtomIndex, arity| {
                let key = cache_key(module, name, arity);
                if let Some(entry) = entries.remove(&key)
                    && entry.ext_callable()
                {
                    let target = entry.target();
                    cache
                        .dispatch
                        .clear_target_ptr_if(&key.mfa(), std::ptr::from_ref(&target.target));
                }
                fallbacks.insert(key, StaticEntryFallback::RuntimeDeopt);
            };
            if scc_group.is_empty() {
                retire(func, arity);
            } else {
                for (name, arity) in scc_group {
                    retire(name, *arity);
                }
            }
        }

        let mut cache = self.cache.borrow_mut();
        demote_recursion_set(&mut cache, module, func, arity, scc_group);
    }

    fn record_static_fallback(
        &self,
        module: &DreamModule,
        func: &AtomIndex,
        arity: u32,
        reason: StaticEntryFallback,
    ) {
        self.static_fallbacks
            .borrow_mut()
            .insert(cache_key(module, func, arity), reason);
        self.cache
            .borrow_mut()
            .mark_interpreter_only(module, func, arity);
    }

    #[allow(clippy::too_many_arguments)]
    fn try_retained_process_call(
        &self,
        module: &DreamModule,
        current: Option<&DreamModule>,
        func: &AtomIndex,
        arity: u32,
        x_regs: &mut Vec<Term>,
        bif_table: &Arc<BifTable>,
        fcalls: &mut i32,
        allow_native_yield: bool,
        owned_module: Option<&Arc<DreamModule>>,
        code_load_epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        fast_resume_ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    ) -> Option<LeafJitOutcome> {
        let key = cache_key(module, func, arity);
        if !self.static_entries.borrow().contains_key(&key)
            && !self.static_fallbacks.borrow().contains_key(&key)
        {
            match self.install_static_entry(
                module,
                current,
                func,
                arity,
                bif_table,
                code_load_epoch,
            ) {
                StaticEntryInstall::Absent => return None,
                StaticEntryInstall::NonNative(reason) => {
                    self.record_static_fallback(module, func, arity, reason);
                    return Some(LeafJitOutcome::InterpreterOnly);
                }
                StaticEntryInstall::Installed => {}
                StaticEntryInstall::EpochChanged => {
                    return Some(LeafJitOutcome::NotCompiled);
                }
            }
        }
        if self.static_fallbacks.borrow().contains_key(&key) {
            return Some(LeafJitOutcome::InterpreterOnly);
        }
        if !self.static_entries.borrow().contains_key(&key) {
            return None;
        }
        Some(dreamvm_interp::LeafJitHook::try_call(
            self,
            module,
            func,
            arity,
            x_regs,
            bif_table,
            fcalls,
            allow_native_yield,
            owned_module,
            code_load_epoch,
            fast_resume_ctx,
        ))
    }
}

/// Demote a recursion unit to `interpreter_only`. For a MUTUAL-recursion member
/// this is the WHOLE SCC (`scc_group`): a still-compiled member must never
/// native-call a demoted member's freed code, so every member is removed from
/// `compiled` and marked interpreter_only together. For a leaf / `|S|=1`
/// self-recursion (`scc_group` empty) it is just the one MFA -- exactly the
/// increment-1 behaviour. Sound throughout: the interpreter is always a correct
/// executor.
#[cfg(feature = "unsafe-jit")]
fn demote_recursion_set(
    cache: &mut JitCache,
    module: &DreamModule,
    func: &AtomIndex,
    arity: u32,
    scc_group: &[(AtomIndex, u32)],
) {
    if scc_group.is_empty() {
        cache.retire(module, func, arity);
        cache.mark_interpreter_only(module, func, arity);
    } else {
        for (n, a) in scc_group {
            cache.retire(module, n, *a);
            cache.mark_interpreter_only(module, n, *a);
        }
    }
}

#[cfg(feature = "unsafe-jit")]
use dreamvm_interp::LeafJitOutcome;

#[cfg(feature = "unsafe-jit")]
impl dreamvm_interp::LeafJitHook for CraneliftLeafJit {
    #[allow(clippy::too_many_arguments)]
    fn try_call(
        &self,
        module: &DreamModule,
        func: &AtomIndex,
        arity: u32,
        x_regs: &mut Vec<Term>,
        bif_table: &Arc<BifTable>,
        fcalls: &mut i32,
        allow_native_yield: bool,
        owned_module: Option<&Arc<DreamModule>>,
        code_load_epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        fast_resume_ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    ) -> LeafJitOutcome {
        // Native-stack guard FIRST (before any work): a body-recursive callee
        // lowered as a `call_function` call-out bounces interp<->JIT on the
        // machine stack. When headroom is low, defer to the interpreter -- which
        // carries the recursion on its heap-allocated `call_stack` with no
        // machine-stack growth -- so deep recursion cannot overflow the thread
        // stack. TRANSIENT (headroom returns as the recursion unwinds), so
        // `NotCompiled` (ask again next call), not `InterpreterOnly`. See
        // `JIT_STACK_RED_ZONE`.
        if native_stack_headroom_low() {
            return LeafJitOutcome::NotCompiled;
        }

        // Hot-reload invalidation FIRST (before any cache borrow): if a code load
        // has landed since this cache was synced, drop the whole stale cache so a
        // reloaded module's next call recompiles the NEW code instead of running
        // the stale compiled body. See `Self::sync_epoch` (P0).
        self.sync_epoch(code_load_epoch);

        // Resolve to a compiled code pointer, or a non-`Ran` outcome that leaves
        // the callee to the interpreter. `InterpreterOnly` vs `NotCompiled` is
        // load-bearing: the interpreter caches the former so a hot never-JIT callee
        // (recursion / unsupported or looping op) is not re-asked on every call.
        // Never delegate a miss to `call_function` -- it runs in a FRESH context
        // without the current process, so a non-leaf with side effects must NOT go
        // there; only a leaf that actually compiled runs here. The cache / compiler
        // borrows are released before `execute_jit` so a deopt's re-entrant
        // `call_function` cannot double-borrow.
        let key = cache_key(module, func, arity);
        if !self.static_entries.borrow().contains_key(&key)
            && !self.static_fallbacks.borrow().contains_key(&key)
        {
            let current = fast_resume_ctx
                .and_then(|ctx| ctx.module_table.as_ref())
                .and_then(|module_table| module_table.get(&module.name))
                .map(Arc::as_ref);
            match self.install_static_entry(
                module,
                current,
                func,
                arity,
                bif_table,
                code_load_epoch,
            ) {
                StaticEntryInstall::Absent => {}
                StaticEntryInstall::NonNative(reason) => {
                    self.record_static_fallback(module, func, arity, reason);
                    return LeafJitOutcome::InterpreterOnly;
                }
                StaticEntryInstall::Installed => {}
                StaticEntryInstall::EpochChanged => return LeafJitOutcome::NotCompiled,
            }
        }
        let static_code = self.static_entries.borrow().get(&key).map(|entry| {
            let code = NativeCodeHandle {
                code_ptr: entry.code_ptr(),
                code_ctx: entry.code_ctx(),
            };
            (
                code,
                entry.recursive(),
                entry.scc_group().to_vec(),
                allow_native_yield
                    .then(|| entry.native_recursion_sites())
                    .flatten()
                    .map(|sites| (code, sites)),
            )
        });
        let runs_static_code = static_code.is_some();
        let (
            code,
            recursive,
            scc_group,
            has_ext_calls,
            native_resume_code,
            mut native_recursion_sites,
        ) = if let Some((code, recursive, scc_group, native_resume)) = static_code {
            let (native_resume_code, native_recursion_sites) = native_resume.unzip();
            (
                code,
                recursive,
                scc_group,
                false,
                native_resume_code,
                native_recursion_sites,
            )
        } else {
            let mut cache = self.cache.borrow_mut();
            match cache.lookup(&key) {
                JitCacheLookup::Compiled(c) => {
                    if c.process_aware {
                        return LeafJitOutcome::NotCompiled;
                    }
                    let native_resume_code = c.resume_handle();
                    let native_recursion_sites =
                        if allow_native_yield && native_resume_code.is_some() {
                            Some(Arc::clone(&c.native_recursion_sites))
                        } else {
                            None
                        };
                    (
                        c.entry_handle(),
                        c.recursive,
                        c.scc_group.clone(),
                        c.has_ext_calls,
                        native_resume_code,
                        native_recursion_sites,
                    )
                }
                JitCacheLookup::InterpreterOnly => return LeafJitOutcome::InterpreterOnly,
                JitCacheLookup::Unknown => {
                    // Hotness gate: count the call; run it in the interpreter until it
                    // has been seen `JIT_HOTNESS_THRESHOLD` times, then compile. Avoids
                    // spending Cranelift time on cold leaves. Cold -> `NotCompiled`
                    // (keep asking); it may still become hot.
                    let hot = {
                        let mut counts = self.call_counts.borrow_mut();
                        let c = counts.entry(key.clone()).or_insert(0);
                        *c += 1;
                        *c >= JIT_HOTNESS_THRESHOLD
                    };
                    if !hot {
                        return LeafJitOutcome::NotCompiled;
                    }
                    // Cross-module `CallExt` target view (P2): every ALREADY-COMPILED
                    // callee -> `(FuncId, is_ext_callable)`. `compile_function_with_ext`
                    // native-lowers a `CallExt` whose target is present + ext_callable
                    // (epoch-guarded), and defers otherwise. The epoch was just synced
                    // (`sync_epoch` at the top), so `code_load_epoch` snapshotted inside
                    // the compile matches these FuncIds' generation.
                    let ext_view: ExtView = cache
                        .compiled
                        .iter()
                        .filter(|(k, _)| {
                            cache_key_is_current(k, fast_resume_ctx, owned_module.is_some())
                        })
                        .map(|(k, c)| {
                            (
                                k.mfa(),
                                ExtTargetView {
                                    ext_callable: c.ext_callable,
                                    raw_fixnum: c.raw_ext_fixnum,
                                    code_ptr: c.code_ptr,
                                },
                            )
                        })
                        .collect();
                    // The generation this compile is FOR: the epoch value the
                    // cache was just synced to (`sync_epoch` at the top).
                    let generation = self
                        .epoch
                        .borrow()
                        .as_ref()
                        .map(|(_, observed)| *observed)
                        .unwrap_or_else(|| code_load_epoch.load());
                    let mut compiler = self.compiler.borrow_mut();
                    match compiler.compile_function_with_ext(
                        module,
                        func.clone(),
                        arity,
                        &ext_view,
                        code_load_epoch,
                        &mut cache.dispatch,
                    ) {
                        Ok(compiled) => {
                            // A mutual-recursion compile also registers the SCC
                            // siblings under their own keys (each owns its literals),
                            // so a direct sibling call finds compiled code.
                            insert_compiled_with_siblings(
                                &mut cache, module, func, arity, compiled,
                            );
                            // A0: publish an `ext_callable` compile into its
                            // dispatch slot so already-compiled callers
                            // (routing through the trampoline until now) go
                            // native-to-native on their next run. A no-op when
                            // no caller has referenced the slot yet ONLY in
                            // the sense that it creates the slot eagerly;
                            // either way the entry is ready before any caller
                            // can observe it.
                            if module_is_current(module, fast_resume_ctx, owned_module.is_some())
                                && let Some((ptr, true)) = cache
                                    .compiled
                                    .get(&key)
                                    .map(|c| (c.code_ptr, c.ext_callable))
                            {
                                cache.dispatch.install(&key.mfa(), ptr, generation);
                            }
                        }
                        Err(_) => {
                            // Not a JIT-able leaf (recursion / unsupported/looping op)
                            // -> permanently interpreter-only; tell the caller to stop
                            // asking.
                            cache.mark_interpreter_only(module, func, arity);
                            return LeafJitOutcome::InterpreterOnly;
                        }
                    }
                    match cache.compiled.get(&key) {
                        // A recursive member also carries its SCC's `scc_group`
                        // (empty for a leaf or `|S|=1` self-recursion) so the
                        // burst branch can key the deopt backstop on the entry and
                        // demote the whole set together.
                        Some(c) => {
                            let native_resume_code = c.resume_handle();
                            let native_recursion_sites =
                                if allow_native_yield && native_resume_code.is_some() {
                                    Some(Arc::clone(&c.native_recursion_sites))
                                } else {
                                    None
                                };
                            (
                                c.entry_handle(),
                                c.recursive,
                                c.scc_group.clone(),
                                c.has_ext_calls,
                                native_resume_code,
                                native_recursion_sites,
                            )
                        }
                        // Should not happen (just inserted), but be safe: retry
                        // next call.
                        None => return LeafJitOutcome::NotCompiled,
                    }
                }
            }
        };

        // Native code WILL run (a code_ptr resolved): NOW grow the bank to the
        // full JIT width the codegen's fixed X offsets require -- this covers
        // BOTH the recursion-burst and leaf branches below. Lazy on purpose:
        // growing in the interpreter's prelude widened every hook-touched
        // process's bank permanently, and the per-slot GC rootset roots the full
        // allocated bank under the C4 flip (a measured ~4pp of pingpong CPU for
        // processes that never compile anything). Grows once per NATIVE-running
        // process; persists (the codegen requirement is unconditional).
        if x_regs.len() < X_REG_COUNT {
            x_regs.resize(X_REG_COUNT, Term::nil());
        }

        // Count this native run against the bounce-depth guard for the duration it
        // (and any call-out re-entry through it) is on the stack. The entry guard
        // above already read the pre-increment depth, so a body-recursive call-out
        // that re-enters here deeper than the cap defers to the interpreter.
        let _bounce = NativeBounceGuard::enter();
        if runs_static_code {
            STATIC_ENTRY_NATIVE_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        // RECURSION MODE (Shape-1): run the native recursion on a bounded
        // reduction BURST so the machine-stack depth stays bounded (each self-call
        // charges >= 1), then write back the amount actually consumed against the
        // real budget. An `Unwound` outcome flows back to the call-site handler,
        // which reconstructs the interpreter stack and continues (burst
        // exhaustion, real budget remaining) or yields (real budget spent).
        if recursive {
            // Save the args for the defensive BAIL re-run (the native run
            // clobbers `x_regs`). Cheap: `arity` terms, only on the recursion path.
            let saved_args: SmallVec<[Term; 4]> =
                x_regs.iter().take(arity as usize).cloned().collect();
            let real = *fcalls;
            // Bound the native machine-stack depth at the burst. When the process
            // still has budget, clamp the burst to it so the yield lands at the
            // slot boundary; when the budget is already spent (a resumed yield, or
            // a non-preemptible run that lets `fcalls` go negative), run a full
            // burst so progress does not collapse to one reduction per unwind.
            let burst = if real > 0 {
                real.min(jit_recursion_burst()).max(1)
            } else {
                jit_recursion_burst()
            };
            let mut burst_fcalls = burst;
            let mut outcome = execute_jit_in_epoch(
                code,
                func.clone(),
                arity,
                module,
                owned_module,
                x_regs,
                bif_table.as_ref(),
                Some(bif_table),
                &mut burst_fcalls,
                // Recursion-mode regions make no cross-module call; they unwind
                // to the interpreter, never take the reinterpret path.
                false,
                allow_native_yield && native_resume_code.is_some(),
                None,
                None,
                Some(code_load_epoch),
            );
            // R1b: attach this SCC's continuation-site metadata to the parked state
            // ONCE, here at the initial entry. The interpreter stores it on the
            // process-owned continuation and MOVES it across every re-park, so the
            // hot yield/resume cycle does no per-yield `Arc` refcount traffic (the
            // measured `drop(NativeRecursionYieldState)` row). A NativeRecursionYield
            // outcome implies `native_yield_allowed`, which implies
            // `native_recursion_sites` is `Some`, so the metadata is always present.
            if let LeafJitOutcome::NativeRecursionYield { sites, .. } = &mut outcome {
                *sites = native_recursion_sites.take();
            }
            let consumed = burst - burst_fcalls; // >= 0
            *fcalls = real - consumed;

            // A BAIL abandons this pure typed region. Mark the whole recursion
            // unit interpreter-only first so fallback cannot re-enter stale
            // native siblings. A live caller must perform that fallback in its
            // existing process: restore the call arguments and return
            // NotCompiled. Standalone execution has no caller to resume and
            // keeps the context-free interpreter fallback.
            if LAST_RUN_BAILED.with(|b| b.get()) {
                self.demote_entry_set(module, func, arity, &scc_group);
                if owned_module.is_some() {
                    for (i, arg) in saved_args.iter().enumerate() {
                        x_regs[i] = arg.clone();
                    }
                    return LeafJitOutcome::NotCompiled;
                }
                let module = owned_module
                    .map(Arc::clone)
                    .unwrap_or_else(|| Arc::new(module.clone()));
                return LeafJitOutcome::Ran(
                    dreamvm_interp::call_function_shared_with_epoch_and_bif_table(
                        module,
                        func.clone(),
                        &saved_args,
                        bif_table,
                        Arc::clone(code_load_epoch),
                    ),
                );
            }

            // Demotion: a NON-budget unwind (a specialisation miss / raise, so the
            // burst budget still had room) counts toward the deopt backstop -- a
            // recursion that guard-misses every burst (e.g. float-heavy) is demoted
            // to interpreter_only exactly like a thrashing leaf. A budget unwind
            // (burst spent) is normal operation and is NOT counted. For a mutual
            // SCC the counter keys on the ENTRY (`scc_group[0]`) so every member
            // shares one counter and the whole set demotes together.
            if matches!(outcome, LeafJitOutcome::Unwound { .. }) && burst_fcalls > 0 {
                let counter_key = match scc_group.first() {
                    Some((n, a)) => cache_key(module, n, *a),
                    None => cache_key(module, func, arity),
                };
                let demote = {
                    let mut counts = self.deopt_counts.borrow_mut();
                    let c = counts.entry(counter_key).or_insert(0);
                    *c += 1;
                    *c >= JIT_DEOPT_DEMOTE_THRESHOLD
                };
                if demote {
                    self.demote_entry_set(module, func, arity, &scc_group);
                }
            }
            if runs_static_code && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
                STATIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            #[cfg(feature = "test-observability")]
            if !runs_static_code && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
                DYNAMIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return outcome;
        }

        // Native region: runs DIRECTLY over the caller's `x_regs` (args already at
        // [0..arity]); shims allocate into the running process's thread-local
        // arena; the result is `x_regs[0]`. `execute_jit` returns the outcome
        // (`Ran` result, or `Yielded` for a self-tail loop that spent its budget)
        // and threads the reduction budget through `fcalls`.
        //
        // NATIVE-RESUME for self-tail loops (#25): a self-tail region that spends
        // its budget returns `Yielded`. Rather than unwind native -> interp ->
        // scheduler and pay the per-continuation-slot ctx REBUILD on re-entry,
        // consult the FAIR world-quiet gate and, if the world is quiet, re-arm
        // `fcalls` and re-enter the JIT DIRECTLY, staying native. The X bank
        // preserves loop state across yields, so no resume state is needed, and
        // the loop is FLAT (constant machine-stack depth), honouring the red
        // zone. The gate is re-consulted before EVERY refill (never snapshotted),
        // so a due timer / cross-scheduler wake / code load / observer-turned-on
        // breaks the batch within one slot -- the exact per-slot fairness the
        // scheduler-side R2 gate gives.
        //
        // Reduction accounting stays faithful: each iteration charges
        // `budget_before_iter - *fcalls`; the running total is written back so
        // the caller charges the true reductions consumed across the whole batch
        // (which may exceed one slot's budget -- that is the point -- leaving
        // `*fcalls` negative, reset to `SLOT_BUDGET` at the next scheduler slot).
        let budget_before = *fcalls;
        let epoch0 = code_load_epoch.load();
        let mut total_consumed: i32 = 0;
        let mut continuation_slots = 0u32;
        let outcome = loop {
            let before = *fcalls;
            let iter_outcome = execute_jit_in_epoch(
                code,
                func.clone(),
                arity,
                module,
                owned_module,
                x_regs,
                bif_table.as_ref(),
                Some(bif_table),
                fcalls,
                // Every LIVE call can re-run through the caller's dispatcher.
                // This preserves the process's stack, arena, exception state,
                // epoch, and reduction budget, and avoids constructing a fresh
                // interpreter process + deep-copying its arguments. Standalone
                // entries pass `owned_module = None` and retain the context-free
                // fallback below. `has_ext_calls` remains an explicit reason to
                // reinterpret even for callers that do not carry an owned module.
                has_ext_calls || owned_module.is_some(),
                allow_native_yield,
                None,
                None,
                Some(code_load_epoch),
            );
            total_consumed = total_consumed.saturating_add(before - *fcalls);

            // The deopt backstop is handled AFTER the loop via threshold demotion.
            // A deopt produces a non-Yielded outcome (Ran/NotCompiled), so the
            // loop breaks naturally without an explicit deopt check here.
            if matches!(iter_outcome, LeafJitOutcome::Yielded)
                && native_resume_world_quiet(
                    fast_resume_ctx,
                    code_load_epoch,
                    continuation_slots,
                    epoch0,
                )
            {
                continuation_slots += 1;
                *fcalls = jit_recursion_burst();
                continue;
            }

            break iter_outcome;
        };
        *fcalls = budget_before.saturating_sub(total_consumed);

        // Deopt backstop: if this run re-ran in the interpreter (a specialization
        // miss the compiled leaf can never satisfy), count it; once a leaf has
        // deopted `JIT_DEOPT_DEMOTE_THRESHOLD` times, demote it to
        // interpreter_only so it stops paying the wasted native entry every call.
        // (try_call returns `InterpreterOnly` early for a demoted key, so this is
        // stable -- no recompile/re-demote thrash.) Sound: the interpreter is
        // always a correct executor of the leaf.
        let deopted = LAST_RUN_DEOPTED.with(|d| d.get());
        if deopted {
            let key = cache_key(module, func, arity);
            let demote = {
                let mut counts = self.deopt_counts.borrow_mut();
                let c = counts.entry(key.clone()).or_insert(0);
                *c += 1;
                *c >= JIT_DEOPT_DEMOTE_THRESHOLD
            };
            if demote {
                self.demote_entry_set(module, func, arity, &[]);
            }
        }
        if runs_static_code && !deopted && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
            STATIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(feature = "test-observability")]
        if !runs_static_code && !deopted && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
            DYNAMIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn try_process_call(
        &self,
        module: &DreamModule,
        func: &AtomIndex,
        arity: u32,
        x_regs: &mut Vec<Term>,
        bif_table: &Arc<BifTable>,
        proc_ctx: &mut dreamvm_interp::ProcessBifCtx<'_>,
        fcalls: &mut i32,
        allow_native_yield: bool,
        owned_module: Option<&Arc<DreamModule>>,
    ) -> LeafJitOutcome {
        // Native-stack guard: identical rationale to `try_call` -- defer a
        // machine-stack-bouncing recursive callee to the interpreter when
        // headroom is low. Covers the process-aware branch below; the
        // `!process_jit_ops_enabled()` delegation to `try_call` is guarded there
        // too, but checking here keeps the process path bounded on its own.
        if native_stack_headroom_low() {
            return LeafJitOutcome::NotCompiled;
        }

        let code_load_epoch = Arc::clone(&proc_ctx.code_load_epoch);
        self.sync_epoch(&code_load_epoch);

        if !process_jit_ops_enabled() {
            return self.try_call(
                module,
                func,
                arity,
                x_regs,
                bif_table,
                fcalls,
                allow_native_yield,
                owned_module,
                &code_load_epoch,
                Some(&*proc_ctx),
            );
        }

        if !dreamvm_interp::process_jit_context_admitted(proc_ctx) {
            return LeafJitOutcome::NotCompiled;
        }

        let current = proc_ctx
            .module_table
            .as_ref()
            .and_then(|module_table| module_table.get(&module.name))
            .map(Arc::as_ref);
        if let Some(outcome) = self.try_retained_process_call(
            module,
            current,
            func,
            arity,
            x_regs,
            bif_table,
            fcalls,
            allow_native_yield,
            owned_module,
            &code_load_epoch,
            Some(&*proc_ctx),
        ) {
            return outcome;
        }

        enum ProcessCallPlan {
            RunProcess(NativeCodeHandle),
            RunPure,
            Finish(LeafJitOutcome),
        }

        let key = cache_key(module, func, arity);
        let plan = {
            let mut cache = self.cache.borrow_mut();
            match cache.lookup(&key) {
                JitCacheLookup::Compiled(c) => {
                    if c.process_aware {
                        ProcessCallPlan::RunProcess(c.entry_handle())
                    } else {
                        ProcessCallPlan::RunPure
                    }
                }
                JitCacheLookup::InterpreterOnly => {
                    ProcessCallPlan::Finish(LeafJitOutcome::InterpreterOnly)
                }
                JitCacheLookup::Unknown => {
                    let hot = {
                        let mut counts = self.call_counts.borrow_mut();
                        let c = counts.entry(key.clone()).or_insert(0);
                        *c += 1;
                        *c >= JIT_HOTNESS_THRESHOLD
                    };
                    if !hot {
                        return LeafJitOutcome::NotCompiled;
                    }

                    let compiled = {
                        let mut compiler = self.compiler.borrow_mut();
                        compiler.compile_process_function(module, func.clone(), arity)
                    };
                    match compiled {
                        Ok(compiled) => {
                            insert_compiled_with_siblings(
                                &mut cache, module, func, arity, compiled,
                            );
                            match cache.compiled.get(&key) {
                                Some(c) if c.process_aware => {
                                    ProcessCallPlan::RunProcess(c.entry_handle())
                                }
                                Some(_) => ProcessCallPlan::RunPure,
                                None => ProcessCallPlan::Finish(LeafJitOutcome::NotCompiled),
                            }
                        }
                        Err(_) => ProcessCallPlan::RunPure,
                    }
                }
            }
        };

        let code = match plan {
            ProcessCallPlan::RunProcess(code) => code,
            ProcessCallPlan::RunPure => {
                return self.try_call(
                    module,
                    func,
                    arity,
                    x_regs,
                    bif_table,
                    fcalls,
                    allow_native_yield,
                    owned_module,
                    &code_load_epoch,
                    Some(&*proc_ctx),
                );
            }
            ProcessCallPlan::Finish(outcome) => return outcome,
        };

        if x_regs.len() < X_REG_COUNT {
            x_regs.resize(X_REG_COUNT, Term::nil());
        }

        // Bounce-depth bracket (mirrors `try_call`): a process-aware native region
        // that calls out and re-enters deeper than the cap defers to the interpreter.
        let _bounce = NativeBounceGuard::enter();

        let outcome = execute_jit_in_epoch(
            code,
            func.clone(),
            arity,
            module,
            owned_module,
            x_regs,
            bif_table.as_ref(),
            Some(bif_table),
            fcalls,
            true,
            false,
            None,
            Some(proc_ctx),
            Some(&code_load_epoch),
        );

        if LAST_RUN_DEOPTED.with(|d| d.get()) {
            let mut cache = self.cache.borrow_mut();
            cache.retire_key(&key);
            cache.mark_interpreter_only(module, func, arity);
        }

        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn resume_native_recursion(
        &self,
        module: &DreamModule,
        state: &NativeRecursionYieldState,
        x_regs: &mut Vec<Term>,
        bif_table: &Arc<BifTable>,
        fcalls: &mut i32,
        allow_native_yield: bool,
        code_load_epoch: &Arc<dreamvm_interp::CodeLoadEpoch>,
        fast_resume_ctx: Option<&dreamvm_interp::ProcessBifCtx<'_>>,
    ) -> LeafJitOutcome {
        self.sync_epoch(code_load_epoch);
        let key = cache_key(module, &state.function, state.arity);
        let static_code = self.static_entries.borrow().get(&key).and_then(|entry| {
            entry.has_native_resume().then(|| {
                (
                    NativeCodeHandle {
                        code_ptr: entry.code_ptr(),
                        code_ctx: entry.code_ctx(),
                    },
                    entry.scc_group().to_vec(),
                )
            })
        });
        let runs_static_code = static_code.is_some();
        let (code, scc_group) = if let Some(static_code) = static_code {
            static_code
        } else {
            let cache = self.cache.borrow();
            let JitCacheLookup::Compiled(c) = cache.lookup(&key) else {
                return LeafJitOutcome::NotCompiled;
            };
            let Some(code) = c.resume_handle() else {
                return LeafJitOutcome::NotCompiled;
            };
            (code, c.scc_group.clone())
        };

        if x_regs.len() < X_REG_COUNT {
            x_regs.resize(X_REG_COUNT, Term::nil());
        }

        // NATIVE-RESUME LOOP (#25): instead of returning to the scheduler on each
        // JITFRAME_NATIVE_RECURSION_YIELD (and paying the per-continuation-slot
        // ctx REBUILD on re-entry, ~26% of the fib row), consult the FAIR
        // world-quiet gate and, if quiet, refill the budget and re-enter the JIT
        // directly within this resume call -- batching multiple yields. Each
        // re-entry is a fresh `execute_jit` at the SAME machine-stack depth (the
        // recursion is carried in the parked continuation state, not the machine
        // stack), so the loop is FLAT and does not deepen the stack -- the red
        // zone stays honoured. The gate is re-consulted before every refill
        // (never snapshotted), so per-slot fairness is preserved. Total reduction
        // consumption is tracked and reported via *fcalls so
        // process_info(reductions) stays correct.
        let epoch0 = code_load_epoch.load();
        let initial_fcalls = *fcalls;
        let mut total_consumed: i32 = 0;
        let mut owned_state: Option<NativeRecursionYieldState> = None;
        let mut continuation_slots = 0u32;

        loop {
            let resume_ref = owned_state.as_ref().unwrap_or(state);
            let real = *fcalls;
            let burst = if real > 0 {
                real.min(jit_recursion_burst()).max(1)
            } else {
                jit_recursion_burst()
            };
            let mut burst_fcalls = burst.saturating_sub(1);
            if runs_static_code {
                STATIC_ENTRY_NATIVE_RESUMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let outcome = execute_jit_in_epoch(
                code,
                resume_ref.function.clone(),
                resume_ref.arity,
                module,
                // A native-recursion resume never reaches the same-module deopt
                // re-run (its deopt restores args + returns NotCompiled), so no
                // shared Arc is needed here.
                None,
                x_regs,
                bif_table.as_ref(),
                Some(bif_table),
                &mut burst_fcalls,
                false,
                allow_native_yield,
                Some(resume_ref),
                None,
                Some(code_load_epoch),
            );
            let consumed = burst - burst_fcalls;
            total_consumed = total_consumed.saturating_add(consumed);

            if LAST_RUN_BAILED.with(|b| b.get()) {
                self.demote_entry_set(module, &resume_ref.function, resume_ref.arity, &scc_group);
                *fcalls = initial_fcalls.saturating_sub(total_consumed);
                return LeafJitOutcome::NotCompiled;
            }

            if matches!(outcome, LeafJitOutcome::Unwound { .. }) && burst_fcalls > 0 {
                let counter_key = match scc_group.first() {
                    Some((n, a)) => cache_key(module, n, *a),
                    None => cache_key(module, &resume_ref.function, resume_ref.arity),
                };
                let demote = {
                    let mut counts = self.deopt_counts.borrow_mut();
                    let c = counts.entry(counter_key).or_insert(0);
                    *c += 1;
                    *c >= JIT_DEOPT_DEMOTE_THRESHOLD
                };
                if demote {
                    self.demote_entry_set(
                        module,
                        &resume_ref.function,
                        resume_ref.arity,
                        &scc_group,
                    );
                }
            }

            // Native-resume: if the JIT yielded AND the world is quiet, update the
            // state and re-enter with a fresh budget. The yield state is MOVED
            // (not cloned) to avoid per-iteration allocation. `native_resume_
            // world_quiet` re-consults the burst cap, red zone, reload epoch, ctx
            // facts, and the scheduler probe on EVERY refill.
            if let LeafJitOutcome::NativeRecursionYield { state: ys, .. } = outcome {
                if native_resume_world_quiet(
                    fast_resume_ctx,
                    code_load_epoch,
                    continuation_slots,
                    epoch0,
                ) {
                    continuation_slots += 1;
                    owned_state = Some(ys);
                    *fcalls = jit_recursion_burst();
                    continue;
                }
                // World not quiet (or burst cap hit): report consumption and
                // unwind to the scheduler. The interpreter re-park moves the
                // metadata off the parked continuation (R1b), so this resume
                // re-yield carries none.
                *fcalls = initial_fcalls.saturating_sub(total_consumed);
                return LeafJitOutcome::NativeRecursionYield {
                    state: ys,
                    sites: None,
                };
            }

            // Non-yield outcome (OK, DEOPT, UNWOUND, etc.): report consumption.
            *fcalls = initial_fcalls.saturating_sub(total_consumed);
            if runs_static_code && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
                STATIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            #[cfg(feature = "test-observability")]
            if !runs_static_code && matches!(&outcome, LeafJitOutcome::Ran(Ok(_))) {
                DYNAMIC_ENTRY_NATIVE_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return outcome;
        }
    }
}

/// The factory the top-level VM registers via
/// [`dreamvm_interp::register_leaf_jit_factory`]. Builds this thread's hook.
///
/// # Panics
///
/// Panics if Cranelift cannot initialize (a host or ISA problem, not a
/// runtime condition). The VM treats hook construction failure as fatal
/// because a working Cranelift backend is expected on any supported host.
#[cfg(feature = "unsafe-jit")]
pub fn leaf_jit_factory() -> Box<dyn dreamvm_interp::LeafJitHook> {
    Box::new(CraneliftLeafJit::new().expect("Cranelift JIT failed to initialise"))
}

/// Number of Y-register slots in a JIT scratch Y-stack. `shim_allocate` deopts
/// rather than growing past this, so it is both the slab length and `y_cap`.
#[cfg(feature = "unsafe-jit")]
const JIT_Y_STACK_SLOTS: usize = 256;
const JIT_CONT_STACK_SLOTS: usize = (JIT_RECURSION_BURST as usize) * 2;

/// A recycled per-entry scratch buffer for [`execute_jit`]: the region-local
/// Y-stack (`JIT_Y_STACK_SLOTS` slots, all nil at rest) plus the reserved
/// call-stack. Pooled per thread so the hot seam path does not malloc+zero a
/// fresh Y-stack and a `Box` on every call.
#[cfg(feature = "unsafe-jit")]
struct JitScratch {
    y_stack: Vec<Term>,
    call_stack: Vec<usize>,
    /// Recursion unwind spill buffer (Shape-1). `shim_spill_frame` pushes here;
    /// `execute_jit` `mem::take`s it into a `LeafJitOutcome::Unwound` on an
    /// UNWIND return, leaving it empty for the next recycle. Pooled with the rest
    /// of the scratch so the recursion hot path does not allocate a fresh Vec per
    /// entry.
    unwind: Vec<dreamvm_interp::UnwoundFrame>,
}

#[cfg(feature = "unsafe-jit")]
impl JitScratch {
    fn new() -> Self {
        Self {
            y_stack: vec![Term::nil(); JIT_Y_STACK_SLOTS],
            call_stack: Vec::with_capacity(JIT_CONT_STACK_SLOTS),
            unwind: Vec::new(),
        }
    }
}

#[cfg(feature = "unsafe-jit")]
thread_local! {
    /// Per-thread free-list of reusable [`JitScratch`] buffers. A free-list (not
    /// a single slot) because `execute_jit` RE-ENTERS on the deopt path
    /// (`call_function` -> op_call seam -> `execute_jit`): each live entry holds
    /// its own buffer for the duration of its call, and the list absorbs the max
    /// nesting depth reached. Borrowed only for the O(1) pop/push -- never across
    /// the native call or the deopt `call_function` -- so the re-entrant borrow
    /// is always released first.
    static JIT_SCRATCH_POOL: std::cell::RefCell<Vec<JitScratch>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Execute native code at `code_ptr` with the given arguments.
///
/// # Safety
///
/// `code_ptr` must be a valid JIT-compiled function pointer produced by
/// `JitCompiler::compile_function`. The function must have the signature:
/// `unsafe extern "C" fn(*mut NativeFrame, *const CodeCtx) -> u64`.
///
/// This function is only available with the `unsafe-jit` feature enabled.
#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
#[allow(clippy::too_many_arguments)]
// `code_ptr` is a raw JIT code pointer; its validity is the caller's contract
// (documented in the `# Safety` section) and it is only ever produced by
// `JitCompiler` + invoked behind the `unsafe-jit` gate. Making the fn `unsafe`
// would churn every internal caller for no added safety over the doc contract.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn execute_jit(
    code_ptr: *const u8,
    name: AtomIndex,
    arity: u32,
    module: &DreamModule,
    // The caller's SHARED module `Arc` when it holds one (the live seam does;
    // the standalone/bench entry passes `None`). `module` and `*owned_module`
    // are the SAME module when both are present.
    owned_module: Option<&Arc<DreamModule>>,
    x_regs: &mut [Term],
    bif_table: &BifTable,
    fcalls: &mut i32,
    return_deopt_to_caller: bool,
    native_yield_allowed: bool,
    native_resume: Option<&NativeRecursionYieldState>,
    process_ctx: Option<&mut dreamvm_interp::ProcessBifCtx<'_>>,
) -> LeafJitOutcome {
    let inert_binding = CodeBinding::inert();
    let code_ctx = registered_code_ctx(code_ptr).unwrap_or_else(|| inert_binding.code_ctx());
    execute_jit_in_epoch(
        NativeCodeHandle { code_ptr, code_ctx },
        name,
        arity,
        module,
        owned_module,
        x_regs,
        bif_table,
        None,
        fcalls,
        return_deopt_to_caller,
        native_yield_allowed,
        native_resume,
        process_ctx,
        None,
    )
}

#[cfg(feature = "unsafe-jit")]
#[allow(
    unsafe_code,
    clippy::too_many_arguments,
    clippy::not_unsafe_ptr_arg_deref
)]
fn execute_jit_in_epoch(
    code: NativeCodeHandle,
    name: AtomIndex,
    arity: u32,
    module: &DreamModule,
    owned_module: Option<&Arc<DreamModule>>,
    x_regs: &mut [Term],
    bif_table: &BifTable,
    shared_bif_table: Option<&Arc<BifTable>>,
    fcalls: &mut i32,
    return_deopt_to_caller: bool,
    native_yield_allowed: bool,
    native_resume: Option<&NativeRecursionYieldState>,
    process_ctx: Option<&mut dreamvm_interp::ProcessBifCtx<'_>>,
    code_load_epoch: Option<&Arc<dreamvm_interp::CodeLoadEpoch>>,
) -> LeafJitOutcome {
    // Frame-reuse (S7 live-path fix): the JIT runs DIRECTLY over the caller's
    // register file (`x_regs`), which already holds the args at `[0..arity]` and
    // which a BEAM call is free to clobber (caller-saved). This avoids the
    // ~1024-Term per-call allocation the old fresh-Vec frame paid -- the cost
    // that made the live JIT a NET LOSS vs the interpreter. The caller MUST pass
    // a slice of at least `X_REG_COUNT` (the codegen uses fixed offsets); the
    // seam grows the process register bank before calling.
    debug_assert!(
        x_regs.len() >= X_REG_COUNT,
        "JIT frame needs the full X bank"
    );
    if let Some(resume) = native_resume {
        x_regs[0] = Term::int(resume.current_x0);
    }

    // Save the args for the deopt re-run: `JITFRAME_DEOPT` re-runs the whole
    // leaf in the interpreter from the ORIGINAL args, but the JIT may have
    // clobbered `x_regs[0..arity]` by the time it deopts. Saving `arity` terms
    // is cheap (vs the 1024-Term frame we no longer allocate).
    let saved_args: SmallVec<[Term; 4]> = x_regs.iter().take(arity as usize).cloned().collect();
    // Deopt-backstop signal: assume a clean native run unless the deopt/exception
    // arm below flips it. The live hook reads this right after we return.
    LAST_RUN_DEOPTED.with(|d| d.set(false));
    // Recursion BAIL signal: cleared here, set only by the defensive BAIL arm.
    LAST_RUN_BAILED.with(|b| b.set(false));

    // Per-entry scratch REUSE (perf probe, behaviour-identical): the region-local
    // Y-stack and the reserved call-stack are drawn from a per-thread free-list
    // instead of a fresh `vec![Term::nil(); 256]` + `Box<Vec>` per call. That
    // per-call malloc-and-zero was part of the ~2us seam re-entry the live A/B
    // measured; this reuses the buffers across calls. NOT the S3b frame-reuse:
    // the Y-stack stays region-local (not process-owned / not GC-visible) -- a
    // pure allocation optimisation with identical semantics. A free-list (not a
    // single slot) because a deopt re-enters `call_function` -> op_call seam ->
    // `execute_jit`, so nested entries each need their own buffer.
    let mut scratch = JIT_SCRATCH_POOL
        .with(|p| p.borrow_mut().pop())
        .unwrap_or_else(JitScratch::new);
    debug_assert_eq!(scratch.y_stack.len(), JIT_Y_STACK_SLOTS);
    let (entry_label, cont_len) = if let Some(resume) = native_resume {
        scratch.call_stack.clear();
        let needed = resume.cont_stack.len() + 2;
        if needed > scratch.call_stack.capacity() {
            JIT_SCRATCH_POOL.with(|p| p.borrow_mut().push(scratch));
            return LeafJitOutcome::NotCompiled;
        }
        scratch.call_stack.extend_from_slice(&resume.cont_stack);
        scratch.call_stack.push(resume.pending_cont_id);
        scratch.call_stack.push(resume.current_y0 as usize);
        (resume.target_label as usize, scratch.call_stack.len())
    } else {
        (0, 0)
    };

    let mut frame = JitFrame {
        header: JitFrame::abi_header(),
        bif_table: bif_table as *const BifTable,
        module: module as *const DreamModule,
        call_stack: &mut scratch.call_stack as *mut Vec<usize>,
        unwind: &mut scratch.unwind as *mut Vec<dreamvm_interp::UnwoundFrame>,
        process_ctx: process_ctx
            .map(|ctx| ctx as *mut dreamvm_interp::ProcessBifCtx<'_> as *mut std::ffi::c_void)
            .unwrap_or(std::ptr::null_mut()),
        x_regs: x_regs.as_mut_ptr(),
        y_regs: scratch.y_stack.as_mut_ptr(),
        y_len: 0,
        y_cap: JIT_Y_STACK_SLOTS,
        // Typed fused continuations use one id/payload pair for each open
        // one-slot frame: two raw words, matching Y + saved CP exactly.
        stack_words: cont_len,
        fast_stack_limit: dreamvm_gc::young_native_stack_limit(),
        cont_stack: scratch.call_stack.as_mut_ptr(),
        cont_len,
        cont_cap: scratch.call_stack.capacity(),
        entry_label,
        native_yield_allowed: u32::from(native_yield_allowed),
        native_resume_label: 0,
        native_resume_cont_id: 0,
        native_resume_x0: 0,
        native_resume_y0: 0,
        native_resume_y_len: 0,
        native_resume_ip: 0,
        process_resume_ip: 0,
        process_step_tag: 0,
        process_timeout_ip: 0,
        process_timeout_ms: 0,
        append_nil_cache_src: 0,
        append_nil_cache_word: 0,
        append_nil_cache_raw_cost: 0,
        append_nil_cache_valid: 0,
        // The process's live reduction budget: a self-tail loop decrements it per
        // iteration and yields at zero (S3b); a non-looping leaf leaves it as-is.
        fcalls: *fcalls,
        status: JITFRAME_OK,
        exception_ptr: std::ptr::null_mut(),
    };

    // SAFETY: code_ptr is a valid JIT'd function with the declared NativeEntry
    // signature. `CodeBinding` checked the concrete JitCodeCtx when it was
    // constructed; this seam constructed the ABI-headed JitFrame. Both remain
    // live for the duration of the call.
    // This block requires the `unsafe-jit` feature gate (ADR 0009).
    let status: u64 = unsafe {
        let fn_ptr: NativeEntry = std::mem::transmute(code.code_ptr);
        fn_ptr(
            std::ptr::from_mut(&mut frame).cast::<NativeFrame>(),
            code.code_ctx.cast::<CodeCtx>(),
        )
    };

    // Reclaim the exception (if any) before the buffer is cleaned/recycled; it
    // lives outside the scratch buffer (a heap `Box` pointed at by the frame).
    let result = match status as u32 {
        JITFRAME_OK => {
            // Charge the reductions the region actually consumed (a self-tail loop
            // decremented `frame.fcalls` per iteration; a non-looping leaf left it
            // unchanged, so this is a no-op that preserves the existing leaf
            // behaviour). The interpreter continues on the reduced budget.
            *fcalls = frame.fcalls;
            LeafJitOutcome::Ran(Ok(x_regs[0].clone()))
        }
        JITFRAME_YIELD => {
            // S3b: a self-tail loop spent its reduction budget without terminating.
            // The loop state is live in `x_regs` (the process's own bank) and the
            // Y-stack is empty at the backedge (compile-time invariant), so nothing
            // is lost by recycling the scratch. Write back the remaining budget
            // (<= 0); the seam yields the process and the scheduler charges
            // `SLOT_BUDGET - remaining`, then re-enters this call site next slot.
            *fcalls = frame.fcalls;
            LeafJitOutcome::Yielded
        }
        JITFRAME_UNWIND => {
            // Shape-1 recursion: every in-flight activation spilled its
            // `(resume_ip, Y-frame)` into `scratch.unwind` (innermost first).
            // Reclaim any exception object a shim raised before we converted it to
            // an unwind (an unguarded BIF raise sets `exception_ptr` then the
            // codegen unwinds -- the interp re-run rebuilds the authoritative
            // exception + stacktrace, so this one is dropped). Write back the
            // remaining budget so the caller can tell a real budget exhaustion
            // (<= 0 -> yield) from a mere native-burst exhaustion (> 0 -> continue).
            if !frame.exception_ptr.is_null() {
                // SAFETY: exception_ptr was produced by Box::into_raw in a shim.
                unsafe {
                    let _ = take_frame_exception(&mut frame);
                }
            }
            *fcalls = frame.fcalls;
            let frames = std::mem::take(&mut scratch.unwind);
            LeafJitOutcome::Unwound { frames }
        }
        JITFRAME_NATIVE_RECURSION_YIELD => {
            if !frame.exception_ptr.is_null() {
                // SAFETY: exception_ptr was produced by Box::into_raw in a shim.
                unsafe {
                    let _ = take_frame_exception(&mut frame);
                }
            }
            *fcalls = frame.fcalls;
            let cont_stack = if frame.cont_len == 0 {
                Vec::new()
            } else {
                // SAFETY: `cont_stack` points at the scratch Vec allocation and
                // generated code initialized every word below `frame.cont_len`.
                unsafe { std::slice::from_raw_parts(frame.cont_stack, frame.cont_len).to_vec() }
            };
            LeafJitOutcome::NativeRecursionYield {
                state: NativeRecursionYieldState {
                    function: name.clone(),
                    arity,
                    target_label: frame.native_resume_label as u32,
                    pending_cont_id: frame.native_resume_cont_id,
                    current_x0: frame.native_resume_x0,
                    current_y0: frame.native_resume_y0,
                    current_y_len: frame.native_resume_y_len,
                    current_resume_ip: frame.native_resume_ip,
                    cont_stack,
                },
                // R1b: the SCC's continuation-site metadata is attached ONCE by the
                // caller (`try_call`) on the initial entry and carried on the parked
                // continuation thereafter; the hot per-yield path stores none, so no
                // `Arc` refcount traffic per budget boundary.
                sites: None,
            }
        }
        JITFRAME_PROCESS_EXIT => {
            *fcalls = frame.fcalls;
            let frames = std::mem::take(&mut scratch.unwind);
            let result = if !frame.exception_ptr.is_null() {
                // SAFETY: exception_ptr was produced by Box::into_raw in a shim.
                let exc = unsafe { take_frame_exception(&mut frame) }
                    .expect("non-null exception pointer must decode");
                Err(InterpError::Exception(exc))
            } else {
                Ok(match frame.process_step_tag {
                    JITFRAME_PROCESS_STEP_CONTINUE => DispatchStep::Continue,
                    JITFRAME_PROCESS_STEP_WAIT => DispatchStep::Wait {
                        resume_ip: frame.process_resume_ip,
                    },
                    JITFRAME_PROCESS_STEP_WAIT_TIMEOUT => DispatchStep::WaitTimeout {
                        resume_ip: frame.process_resume_ip,
                        timeout_ip: frame.process_timeout_ip,
                        timeout_ms: frame.process_timeout_ms,
                    },
                    _ => DispatchStep::Continue,
                })
            };
            LeafJitOutcome::ProcessExit { frames, result }
        }
        JITFRAME_BAIL => {
            // Defensive never-taken path (a recursion-mode end-of-function
            // fall-through). The hook marks the function interpreter_only FIRST
            // (breaking any re-entry cycle) and re-runs from the saved args, so
            // signal via the thread-local and return a neutral placeholder the
            // hook overrides. Reclaim any stray exception + spilled frames.
            if !frame.exception_ptr.is_null() {
                // SAFETY: exception_ptr was produced by Box::into_raw in a shim.
                unsafe {
                    let _ = take_frame_exception(&mut frame);
                }
            }
            scratch.unwind.clear();
            LAST_RUN_BAILED.with(|b| b.set(true));
            LeafJitOutcome::NotCompiled
        }
        // DEOPT / EXCEPTION: re-run the OUTERMOST function from its saved args in
        // the interpreter. Sound because the region tree is PURE (the transitive
        // purity gate rejects any impure callee): the re-run reproduces the exact
        // result on a DEOPT, or the exact exception WITH the faithful multi-frame
        // stacktrace on an EXCEPTION. A JIT-raised exception from a shim deep in a
        // native/inlined callee carries only the leaf error, not the BEAM call
        // chain, so we discard it (reclaiming its `Box` to avoid a leak) and let
        // the interpreter re-run rebuild the authoritative `{M,F,A}` stacktrace. Do
        // NOT write `*fcalls` back here: the re-run charges its own reductions from
        // the process budget, so a partial writeback would double-charge.
        _ => {
            if status as u32 == JITFRAME_EXCEPTION {
                // SAFETY: exception_ptr was produced by Box::into_raw in a shim.
                // Reclaim + drop it; the interp re-run supersedes it.
                unsafe {
                    let _ = take_frame_exception(&mut frame);
                }
            }
            // The native run did NOT complete -- it will re-run in the interpreter.
            // Signal the deopt backstop (the live hook counts these and demotes a
            // persistently-deopting function to interpreter_only).
            LAST_RUN_DEOPTED.with(|d| d.set(true));
            if native_resume.is_some() {
                for (i, a) in saved_args.iter().enumerate() {
                    x_regs[i] = a.clone();
                }
                LeafJitOutcome::NotCompiled
            } else if return_deopt_to_caller {
                // LIVE CALLER: restore the original args and return `NotCompiled`
                // so the caller's `op_call` / `op_call_ext` interprets the callee
                // in the existing process. Besides preserving cross-module
                // late-binding, this keeps the process's arena, stack, exception
                // state, epoch, and reduction budget authoritative. Sound because
                // the region is pure: the partial native run had no observable
                // effect (the epoch guard deopts before a cross-module call; a
                // Tier-2 specialization miss / raise deopts before its own
                // effect). Do NOT charge `*fcalls`: the interpreter re-run charges
                // its own reductions.
                for (i, a) in saved_args.iter().enumerate() {
                    x_regs[i] = a.clone();
                }
                LeafJitOutcome::NotCompiled
            } else if let Some(owned) = owned_module {
                // Same-module leaf / region: re-run from the saved args in the
                // context-free interpreter (sound -- self-contained, no CallExt).
                // The caller's shared module Arc makes the re-run a refcount bump
                // instead of a full `DreamModule::clone` -- the per-level cost of
                // the deep-recursion bounce (sieve).
                LeafJitOutcome::Ran(match (code_load_epoch, shared_bif_table) {
                    (Some(epoch), Some(shared)) => call_function_shared_with_epoch_and_bif_table(
                        Arc::clone(owned),
                        name,
                        &saved_args,
                        shared,
                        Arc::clone(epoch),
                    ),
                    (Some(epoch), None) => dreamvm_interp::call_function_shared_with_epoch(
                        Arc::clone(owned),
                        name,
                        &saved_args,
                        bif_table,
                        Arc::clone(epoch),
                    ),
                    (None, Some(shared)) => call_function_shared_with_bif_table(
                        Arc::clone(owned),
                        name,
                        &saved_args,
                        shared,
                    ),
                    (None, None) => {
                        call_function_shared(Arc::clone(owned), name, &saved_args, bif_table)
                    }
                })
            } else {
                LeafJitOutcome::Ran(match (code_load_epoch, shared_bif_table) {
                    (Some(epoch), Some(shared)) => call_function_shared_with_epoch_and_bif_table(
                        Arc::new(module.clone()),
                        name,
                        &saved_args,
                        shared,
                        Arc::clone(epoch),
                    ),
                    (Some(epoch), None) => dreamvm_interp::call_function_shared_with_epoch(
                        Arc::new(module.clone()),
                        name,
                        &saved_args,
                        bif_table,
                        Arc::clone(epoch),
                    ),
                    (None, Some(shared)) => call_function_shared_with_bif_table(
                        Arc::new(module.clone()),
                        name,
                        &saved_args,
                        shared,
                    ),
                    (None, None) => call_function(module, name, &saved_args, bif_table),
                })
            }
        }
    };

    // Recycle the buffer. Only the live Y slots `[0..y_len]` can hold owned
    // Terms -- the invariant maintained by shim_allocate/deallocate keeps
    // `[y_len..cap]` nil -- so dropping just those (via nil assignment) both
    // frees any leftover heap Terms (a deopt/exception can leave `y_len > 0`)
    // and restores the all-nil precondition the next entry relies on. A clean
    // OK return has `y_len == 0`, so the common path clears nothing. Clamp to
    // the slab size defensively (shim_allocate deopts before exceeding it).
    let live = (frame.y_len).min(JIT_Y_STACK_SLOTS);
    for slot in scratch.y_stack[..live].iter_mut() {
        *slot = Term::nil();
    }
    scratch.call_stack.clear();
    // The UNWIND arm `mem::take`s the buffer (leaving it empty) and BAIL clears
    // it; every other path leaves it empty (no spill). Clear defensively so a
    // recycled buffer never leaks a stale frame into the next entry.
    scratch.unwind.clear();
    JIT_SCRATCH_POOL.with(|p| p.borrow_mut().push(scratch));

    result
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// S3d spike: JIT->JIT native call feasibility (docs/perf/experiments/
// jit-s3-inter-function-inlining.md, S3d). De-risks the ONE core unknown before
// the full compile-graph build: can a function compiled+finalized in one batch
// be CALLED (via its stable `FuncId`, `declare_func_in_func`) by a function
// compiled in a LATER batch, threading the shim ABI and returning the callee's
// status across the native call? That is exactly what a head native-calling an
// already-compiled callee needs. If this holds, the mechanism is GO and the
// remaining S3d work is integration (cache the FuncId, choose native-call vs
// inline, propagate deopt to the outermost re-run) -- not a Cranelift blocker.
// Gated on unsafe-jit because it transmutes + executes JIT'd code (ADR 0009).
#[cfg(all(test, feature = "unsafe-jit"))]
#[allow(unsafe_code)]
mod s3d_spike {
    use cranelift_codegen::Context;
    use cranelift_codegen::ir::types::I64;
    use cranelift_codegen::ir::{AbiParam, Function, InstBuilder, MemFlagsData, UserFuncName};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_jit::{ArenaMemoryProvider, JITBuilder, JITModule};
    use cranelift_module::{Linkage, Module};

    /// A builder with the production contiguous-arena placement: the spike
    /// tests pin cranelift behaviour DREAM relies on, so they must run under
    /// the same memory provider `JitCompiler::new` installs (colocated
    /// cross-batch rel32 calls are only guaranteed in-reach inside one
    /// arena; the default `SystemMemoryProvider` mmaps batches
    /// independently).
    fn arena_builder() -> JITBuilder {
        let mut builder =
            JITBuilder::new(cranelift_module::default_libcall_names()).expect("jit builder");
        let arena =
            ArenaMemoryProvider::new_with_size(super::JIT_ARENA_RESERVE_BYTES).expect("jit arena");
        builder.memory_provider(Box::new(arena));
        builder
    }

    /// A later-compiled `caller` natively calls an earlier-finalized `callee`
    /// (by `FuncId`) with the `(frame_ptr, ctx_ptr) -> status` ABI and returns
    /// the callee's status. Two separate `finalize_definitions` batches, exactly
    /// as S3d needs (the callee is compiled/cached first, the head references it
    /// later). A non-`7` result would mean the cross-batch native call did not
    /// resolve -> the design would need the raw-pointer `call_indirect` fallback.
    #[test]
    fn jitmodule_cross_batch_native_call_returns_callee_status() {
        let mut m = JITModule::new(arena_builder());
        let mut sig = m.make_signature();
        sig.params.push(AbiParam::new(I64)); // frame_ptr
        sig.params.push(AbiParam::new(I64)); // ctx_ptr
        sig.returns.push(AbiParam::new(I64)); // status

        // Batch 1: define + finalize `callee`, which returns the sentinel 7.
        let callee_id = m
            .declare_function("s3d_callee", Linkage::Local, &sig)
            .expect("declare callee");
        {
            let mut ctx = Context::new();
            ctx.func = Function::with_name_signature(
                UserFuncName::user(0, callee_id.as_u32()),
                sig.clone(),
            );
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            b.seal_block(blk);
            let v = b.ins().iconst(I64, 7);
            b.ins().return_(&[v]);
            b.finalize();
            m.define_function(callee_id, &mut ctx)
                .expect("define callee");
            m.clear_context(&mut ctx);
        }
        m.finalize_definitions().expect("finalize batch 1");

        // Batch 2: define + finalize `caller`, which calls the already-finalized
        // `callee` by FuncId and returns its status.
        let caller_id = m
            .declare_function("s3d_caller", Linkage::Local, &sig)
            .expect("declare caller");
        {
            let mut ctx = Context::new();
            ctx.func = Function::with_name_signature(
                UserFuncName::user(0, caller_id.as_u32()),
                sig.clone(),
            );
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            b.seal_block(blk);
            let fp = b.block_params(blk)[0];
            let cp = b.block_params(blk)[1];
            // Reference the earlier-finalized callee by its stable FuncId.
            let fref = m.declare_func_in_func(callee_id, b.func);
            let call = b.ins().call(fref, &[fp, cp]);
            let status = b.inst_results(call)[0];
            b.ins().return_(&[status]);
            b.finalize();
            m.define_function(caller_id, &mut ctx)
                .expect("define caller");
            m.clear_context(&mut ctx);
        }
        m.finalize_definitions().expect("finalize batch 2");

        let caller_ptr = m.get_finalized_function(caller_id);
        // SAFETY: caller_ptr is a finalized JIT function with the declared ABI.
        let status = unsafe {
            let f: extern "C" fn(i64, i64) -> i64 = std::mem::transmute(caller_ptr);
            f(0, 0)
        };
        assert_eq!(
            status, 7,
            "a later-compiled caller must resolve + return the earlier-finalized \
             callee's status via a native JIT->JIT call (the S3d mechanism)"
        );
    }

    /// A caller-provided frame is shared across a native call. This proves a
    /// native callee can write data through the first ABI argument and the caller
    /// can read it after native return -- the primitive `JitFrame.call_stack`
    /// relies on. The callee stores 42 through its `frame` pointer and returns
    /// status 0; the caller calls it, then loads `*frame` and returns that.
    ///
    /// FINDING: this WORKS, so the mechanism is available if S3c ever needs it --
    /// but note the CONTROL-FLOW return (who resumes after the call) rides the
    /// MACHINE stack via the native `call`/`return_`, NOT this channel. So for
    /// pure loop-free S3d, `call_stack` is NOT needed for returns; it stays
    /// reserved for the S3c impure deopt side-table. This test pins that the
    /// channel is real (not that S3d must use it).
    #[test]
    fn native_call_can_return_data_through_the_caller_provided_frame_pointer() {
        let mut m = JITModule::new(arena_builder());
        let mut sig = m.make_signature();
        sig.params.push(AbiParam::new(I64)); // frame_ptr (a *mut i64 side-channel)
        sig.params.push(AbiParam::new(I64)); // code_ctx (unused here)
        sig.returns.push(AbiParam::new(I64)); // status / value

        // Batch 1: callee stores 42 through `frame_ptr`, returns status 0.
        let callee_id = m
            .declare_function("s3d_cs_callee", Linkage::Local, &sig)
            .expect("declare callee");
        {
            let mut ctx = Context::new();
            ctx.func = Function::with_name_signature(
                UserFuncName::user(0, callee_id.as_u32()),
                sig.clone(),
            );
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            b.seal_block(blk);
            let frame_ptr = b.block_params(blk)[0];
            let v = b.ins().iconst(I64, 42);
            b.ins().store(MemFlagsData::trusted(), v, frame_ptr, 0);
            let ok = b.ins().iconst(I64, 0);
            b.ins().return_(&[ok]);
            b.finalize();
            m.define_function(callee_id, &mut ctx)
                .expect("define callee");
            m.clear_context(&mut ctx);
        }
        m.finalize_definitions().expect("finalize batch 1");

        // Batch 2: caller natively calls callee (threading its own frame_ptr),
        // then loads `*frame_ptr` (written by the callee) and returns it.
        let caller_id = m
            .declare_function("s3d_cs_caller", Linkage::Local, &sig)
            .expect("declare caller");
        {
            let mut ctx = Context::new();
            ctx.func = Function::with_name_signature(
                UserFuncName::user(0, caller_id.as_u32()),
                sig.clone(),
            );
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            b.seal_block(blk);
            let fp = b.block_params(blk)[0];
            let cp = b.block_params(blk)[1];
            let fref = m.declare_func_in_func(callee_id, b.func);
            b.ins().call(fref, &[fp, cp]);
            // Read what the callee wrote through the shared frame pointer.
            let read_back = b.ins().load(I64, MemFlagsData::trusted(), fp, 0);
            b.ins().return_(&[read_back]);
            b.finalize();
            m.define_function(caller_id, &mut ctx)
                .expect("define caller");
            m.clear_context(&mut ctx);
        }
        m.finalize_definitions().expect("finalize batch 2");

        let caller_ptr = m.get_finalized_function(caller_id);
        let mut channel: i64 = 0;
        let channel_ptr = (&mut channel as *mut i64) as i64;
        // SAFETY: caller_ptr is a finalized JIT function with the declared ABI;
        // channel_ptr points at a live i64 for the duration of the call.
        let returned = unsafe {
            let f: extern "C" fn(i64, i64) -> i64 = std::mem::transmute(caller_ptr);
            f(channel_ptr, 0)
        };
        assert_eq!(
            returned, 42,
            "caller must read back the value the native callee wrote through the \
             caller-provided frame pointer (the call_stack side-channel)"
        );
        assert_eq!(
            channel, 42,
            "the shared channel slot must hold the callee's write"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{FileTimes, OpenOptions};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    #[cfg(feature = "unsafe-jit")]
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{AtomLowerer, lower};
    use dreamvm_loader::parse_beam;
    #[cfg(feature = "unsafe-jit")]
    use dreamvm_native_code::{AbiKind, AbiLayout, AbiRequirement, NATIVE_ABI_VERSION};
    use dreamvm_native_code::{
        ArtifactDimensions, ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactMaterialKind,
        ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, CpuProfile, Endianness,
        Fingerprint, ObjectFormat, RuntimeIdentity, TargetSpec,
    };

    #[test]
    fn every_catalog_helper_lowers_indirectly_without_an_external_declaration() {
        let bif_table = Arc::new(BifTable::new());
        let compiler = JitCompiler::new(bif_table).expect("test JIT module");
        let signature = main_sig(&compiler.jit_module, None);
        let mut function = Function::with_name_signature(UserFuncName::user(0, 0), signature);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
        let helper_abi = HelperCallAbi {
            signature: builder.import_signature(helper_sig(&compiler.jit_module)),
        };
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let frame = builder.block_params(block)[0];
        let code_ctx = builder.block_params(block)[1];
        let zero = builder.ins().iconst(I64, 0);

        for helper in NativeHelper::ALL {
            emit_helper_call(
                &mut builder,
                &helper_abi,
                helper,
                [frame, code_ctx, zero, zero, zero],
            );
        }
        builder.ins().return_(&[zero]);
        builder.finalize();

        assert!(function.dfg.ext_funcs.is_empty());
        assert_eq!(function.dfg.signatures.len(), 1);
        let indirect_calls = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|&inst| {
                matches!(
                    function.dfg.insts[inst],
                    cranelift_codegen::ir::InstructionData::CallIndirect { .. }
                )
            })
            .count();
        assert_eq!(indirect_calls, NativeHelper::COUNT);
        assert_helper_addresses_are_not_embedded(&function);

        // Keep specialized emitters and future compiler paths from bypassing
        // the ordinal route through a private JIT symbol import.
        let source = include_str!("compiler.rs");
        for forbidden in [
            ["Linkage::", "Import"].concat(),
            ["jit_builder.", "symbol("].concat(),
            ["declare_", "shim"].concat(),
        ] {
            assert!(
                !source.contains(&forbidden),
                "forbidden helper route: {forbidden}"
            );
        }
    }

    #[cfg(feature = "unsafe-jit")]
    static OBSERVED_EXT_CODE_CTX: AtomicUsize = AtomicUsize::new(0);

    #[cfg(feature = "unsafe-jit")]
    extern "C" fn observe_ext_code_ctx(_frame: *mut NativeFrame, code_ctx: *const CodeCtx) -> u64 {
        OBSERVED_EXT_CODE_CTX.store(code_ctx as usize, Ordering::SeqCst);
        u64::from(JITFRAME_DEOPT)
    }

    struct TableLowerer<'a>(&'a AtomTable);

    impl AtomLowerer for TableLowerer<'_> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
            self.0.intern(atom.as_str()).expect("intern must succeed")
        }
    }

    fn test_bif(bif_table: &BifTable, name: &str) -> dreamvm_term::BifRef {
        bif_table
            .lookup("erlang", name, 2)
            .unwrap_or_else(|| panic!("erlang:{name}/2 must be registered"))
    }

    fn lit(term: Term) -> dreamvm_term::OffHeapTerm {
        dreamvm_term::OffHeapTerm::detach(&term)
    }

    fn atom_lit(name: &str) -> dreamvm_term::OffHeapTerm {
        let atom = name.parse::<erly_symbols::Atom>().expect("valid atom");
        lit(Term::atom_indexed(AtomIndex::pack(atom, 1, 0)))
    }

    fn atom_index(name: &str) -> AtomIndex {
        let atom = name.parse::<erly_symbols::Atom>().expect("valid atom");
        AtomIndex::pack(atom, 1, 0)
    }

    fn synthetic_module(
        module_name: &str,
        functions: Vec<(&str, u32, u32, Vec<Instruction>)>,
    ) -> DreamModule {
        let module = atom_index(module_name);
        let mut lowered = Vec::new();
        let mut function_irs = Vec::new();
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        let mut info_label = 1u32;
        for (name, arity, entry, body) in functions {
            let function = atom_index(name);
            offsets.insert(Label(info_label), lowered.len());
            lowered.push(Instruction::Label { n: info_label });
            lowered.push(Instruction::FuncInfo {
                module: module.clone(),
                function: function.clone(),
                arity,
            });
            offsets.insert(Label(entry), lowered.len());
            lowered.push(Instruction::Label { n: entry });
            for instruction in body {
                if let Instruction::Label { n } = &instruction {
                    offsets.insert(Label(*n), lowered.len());
                }
                lowered.push(instruction);
            }
            function_irs.push(FunctionIr {
                name: function,
                arity,
                entry: Label(entry),
            });
            info_label = info_label.max(entry).saturating_add(1);
        }
        DreamModule::with_defaults(module, function_irs, lowered, offsets)
    }

    fn s3d_graph_module() -> DreamModule {
        let mut large_callee = (0..140)
            .map(|_| Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            })
            .collect::<Vec<_>>();
        large_callee.push(Instruction::Return);
        synthetic_module(
            "artifact_s3d",
            vec![
                (
                    "head",
                    1,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 1,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 1,
                            label: Label(4),
                        },
                        Instruction::Return,
                    ],
                ),
                ("callee", 1, 4, large_callee),
            ],
        )
    }

    fn recursion_callout_module() -> DreamModule {
        synthetic_module(
            "artifact_recursion_callout",
            vec![
                (
                    "loop",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "callout",
                    0,
                    4,
                    vec![
                        Instruction::Move {
                            src: Operand::Register(Register::X(0)),
                            dst: Register::X(0),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn recursion_with_yielding_callout_module() -> DreamModule {
        synthetic_module(
            "artifact_yielding_callout",
            vec![
                (
                    "loop",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "yielding",
                    0,
                    4,
                    vec![Instruction::CallOnly {
                        arity: 0,
                        label: Label(4),
                    }],
                ),
            ],
        )
    }

    fn fused_pair_module() -> DreamModule {
        synthetic_module(
            "artifact_fused_pair",
            vec![
                (
                    "left",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "right",
                    0,
                    4,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn tail_cycle_module(name: &str, entries: &[u32]) -> DreamModule {
        let function_names = ["member_a", "member_b", "member_c"];
        assert!(!entries.is_empty());
        assert!(entries.len() <= function_names.len());
        let functions = entries
            .iter()
            .enumerate()
            .map(|(index, &entry)| {
                let next = entries[(index + 1) % entries.len()];
                (
                    function_names[index],
                    1,
                    entry,
                    vec![Instruction::CallOnly {
                        arity: 1,
                        label: Label(next),
                    }],
                )
            })
            .collect();
        synthetic_module(name, functions)
    }

    fn non_fused_non_tail_cycle_module() -> DreamModule {
        synthetic_module(
            "artifact_non_fused_non_tail",
            vec![
                (
                    "left",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::CallOnly {
                            arity: 0,
                            label: Label(4),
                        },
                    ],
                ),
                (
                    "right",
                    0,
                    4,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn capture_compile(module: &DreamModule, entry_label: u32) -> Vec<String> {
        let function = module
            .functions
            .iter()
            .find(|function| function.entry.0 == entry_label)
            .expect("test entry must exist");
        let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("test compiler");
        let (compiled, mut definitions) = with_shared_clif_capture(|| {
            compiler.compile_function(module, function.name.clone(), function.arity)
        });
        compiled.expect("test shape must compile");
        definitions.sort();
        definitions
    }

    fn persistent_test_key(source: dreamvm_ir::BeamSourceIdentity) -> PersistentArtifactKey {
        persistent_test_key_for_target(source, TargetSpec::baseline_x86_64_linux())
    }

    fn persistent_test_key_for_target(
        source: dreamvm_ir::BeamSourceIdentity,
        target: TargetSpec,
    ) -> PersistentArtifactKey {
        PersistentArtifactKey::try_new(
            source,
            ArtifactDimensions {
                schemas: ArtifactSchemaVersions {
                    native_abi: dreamvm_native_code::NATIVE_ABI_VERSION,
                    manifest: 1,
                    lowering: 1,
                    helper: 1,
                    dispatch: 1,
                    admission: 1,
                    deopt: 1,
                    continuation: 1,
                    cost: 1,
                },
                compiler: CompilerIdentity {
                    backend: "cranelift".to_owned(),
                    version: cranelift_object::VERSION.to_owned(),
                    shared_flags: BTreeMap::new(),
                },
                target,
                codegen: CodegenPolicy::initial_static_object(),
                runtime: RuntimeIdentity {
                    otp_release: "test".to_owned(),
                    runtime_profile: "test".to_owned(),
                    runtime_archives: BTreeMap::new(),
                    features: BTreeSet::new(),
                    capabilities: BTreeSet::new(),
                    helper_abi: Fingerprint::new([0x81; 32]),
                    bif_abi: Fingerprint::new([0x82; 32]),
                },
            },
        )
        .expect("real fixture source must admit a persistent test key")
    }

    fn lowered_fixture_module(name: &str, bif_table: &BifTable) -> DreamModule {
        let atoms = AtomTable::default();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed fixture must parse");
        lower(&repr, &TableLowerer(&atoms), bif_table).expect("committed fixture must lower")
    }

    const AOT_DETERMINISM_CHILD_OUTPUT: &str = "DREAM_AOT_DETERMINISM_CHILD_OUTPUT";
    const AOT_DETERMINISM_FIXTURE: &str = "DREAM_AOT_DETERMINISM_FIXTURE";
    const AOT_DETERMINISM_REVERSE_ROOTS: &str = "DREAM_AOT_DETERMINISM_REVERSE_ROOTS";
    const AOT_DETERMINISM_JIT_NAMESPACES: &str = "DREAM_AOT_DETERMINISM_JIT_NAMESPACES";
    const AOT_DETERMINISM_ALLOCATIONS: &str = "DREAM_AOT_DETERMINISM_ALLOCATIONS";
    const AOT_DETERMINISM_WARM_EMITTER: &str = "DREAM_AOT_DETERMINISM_WARM_EMITTER";
    const AOT_DETERMINISM_RUNTIME_PROFILE: &str = "DREAM_AOT_DETERMINISM_RUNTIME_PROFILE";

    #[derive(Debug, PartialEq, Eq)]
    struct DeterminismProduct {
        object: Vec<u8>,
        manifest: Vec<u8>,
    }

    fn read_determinism_product(directory: &Path) -> DeterminismProduct {
        DeterminismProduct {
            object: std::fs::read(directory.join("module.o")).expect("child object"),
            manifest: std::fs::read(directory.join("module.manifest")).expect("child manifest"),
        }
    }

    fn run_determinism_child(
        fixture: &Path,
        output: &Path,
        cwd: &Path,
        reverse_roots: bool,
        jit_namespaces: usize,
        allocations: usize,
        warm_emitter: bool,
        runtime_profile: &str,
    ) -> DeterminismProduct {
        let mut command = Command::new(std::env::current_exe().expect("current test executable"));
        command
            .arg("--exact")
            .arg("compiler::tests::aot_determinism_child")
            .arg("--nocapture")
            .current_dir(cwd)
            .env(AOT_DETERMINISM_CHILD_OUTPUT, output)
            .env(AOT_DETERMINISM_FIXTURE, fixture)
            .env(
                AOT_DETERMINISM_REVERSE_ROOTS,
                if reverse_roots { "1" } else { "0" },
            )
            .env(AOT_DETERMINISM_JIT_NAMESPACES, jit_namespaces.to_string())
            .env(AOT_DETERMINISM_ALLOCATIONS, allocations.to_string())
            .env(
                AOT_DETERMINISM_WARM_EMITTER,
                if warm_emitter { "1" } else { "0" },
            )
            .env(AOT_DETERMINISM_RUNTIME_PROFILE, runtime_profile)
            .env_remove("DREAM_JIT_BUDGET")
            .env_remove("DREAM_JIT_FORCE_INLINE");
        if reverse_roots {
            command
                .env("DREAM_JIT_BUDGET", "1")
                .env("DREAM_JIT_FORCE_INLINE", "1");
        }
        let status = command.status().expect("determinism child must start");
        assert!(status.success(), "determinism child failed: {status}");
        read_determinism_product(output)
    }

    #[test]
    fn aot_determinism_child() {
        let Some(output) = std::env::var_os(AOT_DETERMINISM_CHILD_OUTPUT) else {
            return;
        };
        let fixture =
            PathBuf::from(std::env::var_os(AOT_DETERMINISM_FIXTURE).expect("child fixture path"));
        let reverse_roots =
            std::env::var(AOT_DETERMINISM_REVERSE_ROOTS).expect("child root-order setting") == "1";
        let jit_namespaces = std::env::var(AOT_DETERMINISM_JIT_NAMESPACES)
            .expect("child JIT namespace count")
            .parse::<usize>()
            .expect("JIT namespace count");
        let allocations = std::env::var(AOT_DETERMINISM_ALLOCATIONS)
            .expect("child allocation count")
            .parse::<usize>()
            .expect("allocation count");
        let warm_emitter =
            std::env::var(AOT_DETERMINISM_WARM_EMITTER).expect("child emitter state") == "1";
        let runtime_profile =
            std::env::var(AOT_DETERMINISM_RUNTIME_PROFILE).expect("child runtime profile");

        let retained_allocations = (0..allocations)
            .map(|index| {
                vec![u8::try_from(index % 251).expect("bounded allocation byte"); 17 + index % 4093]
                    .into_boxed_slice()
            })
            .collect::<Vec<_>>();
        for _ in 0..jit_namespaces {
            std::hint::black_box(
                JitSymbolNamespace::fresh()
                    .function_name(NativeFunctionIdentity::new(2, NativeFunctionRole::Entry)),
            );
        }
        std::hint::black_box(&retained_allocations);

        let bif_table = BifTable::new();
        if warm_emitter {
            let warmup_module = lowered_fixture_module("arith", &bif_table);
            let warmup_key = persistent_test_key(warmup_module.metadata.source_identity);
            let warmup = emit_static_module_artifact(&warmup_module, &warmup_key, &bif_table)
                .expect("warm-up production emission")
                .expect("arith fixture must contain admitted definitions");
            warmup
                .manifest()
                .validate_object(warmup.object())
                .expect("warm-up product must validate");
        }

        let bytes = std::fs::read(fixture).expect("child fixture bytes");
        let atoms = AtomTable::default();
        let repr = parse_beam(&bytes).expect("copied committed fixture must parse");
        let mut module =
            lower(&repr, &TableLowerer(&atoms), &bif_table).expect("fixture must lower");
        if reverse_roots {
            module.functions.reverse();
        }
        let mut runtime = persistent_test_key(module.metadata.source_identity)
            .dimensions()
            .runtime
            .clone();
        runtime.runtime_profile = runtime_profile;
        let key = static_artifact_key(module.metadata.source_identity, runtime)
            .expect("real fixture must admit a production key");
        let product = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("production emission")
            .expect("fixture must contain admitted definitions");
        product
            .manifest()
            .validate_object(product.object())
            .expect("child product must validate");

        let output = PathBuf::from(output);
        std::fs::create_dir_all(&output).expect("child output directory");
        std::fs::write(output.join("module.o"), product.object()).expect("child object output");
        std::fs::write(
            output.join("module.manifest"),
            product.manifest().canonical_bytes(),
        )
        .expect("child manifest output");
    }

    #[test]
    fn production_artifact_is_cross_process_environment_independent_and_key_sensitive() {
        let temp = tempfile::tempdir().expect("determinism temp directory");
        let first_root = temp.path().join("short");
        let second_root = temp
            .path()
            .join("a-deliberately-different-and-deeper")
            .join("fixture-root");
        std::fs::create_dir_all(&first_root).expect("first fixture root");
        std::fs::create_dir_all(&second_root).expect("second fixture root");
        let first_fixture = first_root.join("first-name.beam");
        let second_fixture = second_root.join("unrelated-name.bin");
        let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("bin_match");
        std::fs::write(&first_fixture, fixture_bytes).expect("first fixture copy");
        std::fs::write(&second_fixture, fixture_bytes).expect("second fixture copy");
        OpenOptions::new()
            .write(true)
            .open(&first_fixture)
            .expect("first fixture file")
            .set_times(
                FileTimes::new()
                    .set_accessed(UNIX_EPOCH + Duration::from_secs(11))
                    .set_modified(UNIX_EPOCH + Duration::from_secs(13)),
            )
            .expect("first fixture timestamps");
        OpenOptions::new()
            .write(true)
            .open(&second_fixture)
            .expect("second fixture file")
            .set_times(
                FileTimes::new()
                    .set_accessed(UNIX_EPOCH + Duration::from_secs(1_700_000_011))
                    .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_013)),
            )
            .expect("second fixture timestamps");

        let first_output = temp.path().join("first-output");
        let second_output = temp.path().join("second-output");
        let first = run_determinism_child(
            &first_fixture,
            &first_output,
            &first_root,
            false,
            0,
            0,
            false,
            "determinism",
        );
        let second = run_determinism_child(
            &second_fixture,
            &second_output,
            &second_root,
            true,
            4096,
            4096,
            true,
            "determinism",
        );
        assert_eq!(
            first, second,
            "paths, timestamps, root traversal, allocation pointers, JIT namespaces, \
             JIT policy environment, prior production emission, and fresh-process state \
             must not affect the production product"
        );

        let changed_key_output = temp.path().join("changed-key-output");
        let changed_key = run_determinism_child(
            &second_fixture,
            &changed_key_output,
            &second_root,
            true,
            8192,
            8192,
            true,
            "determinism-changed",
        );
        assert_ne!(
            first.object, changed_key.object,
            "the exact persistent key must affect object identity"
        );
        assert_ne!(
            first.manifest, changed_key.manifest,
            "the exact persistent key must affect the canonical manifest"
        );
    }

    fn emit_test_artifact_graph(
        module: &DreamModule,
        roots: impl IntoIterator<Item = u32>,
        bif_table: &BifTable,
    ) -> (ArtifactConsumerPlan, StaticModuleArtifact) {
        let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(raw);
        let graph = ArtifactModulePlan::from_roots(module, key.digest(), bif_table, roots);
        assert!(
            graph.rejected_entries.is_empty(),
            "constructed recipe graph must be fully admitted"
        );
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");
        let product = emit_artifact_module_product_with_key(&plan, module, bif_table, &key)
            .expect("complete material-free recipe graph must produce an artifact");
        (plan, product)
    }

    #[test]
    fn artifact_plan_retains_an_exact_matching_persistent_key() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_callext_b", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let plan = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("the exact raw module/key pair must plan");

        assert_eq!(
            plan.artifact_key,
            ArtifactPlanKey::Persistent(Box::new(key.clone()))
        );
        assert_eq!(plan.artifact_key.digest(), key.digest());
    }

    #[test]
    fn artifact_plan_rejects_a_mismatched_raw_source_key() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_callext_b", &bif_table);
        let foreign = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("foreign committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(foreign);
        let dreamvm_ir::BeamSourceIdentity::RawBeam(module_source) =
            module.metadata.source_identity
        else {
            panic!("lowered fixture must retain raw source identity");
        };

        assert_eq!(
            ArtifactModulePlan::new(&module, &key, &bif_table),
            Err(ArtifactPlanError::SourceMismatch {
                module: module_source.into_bytes(),
                key: key.beam().into_bytes(),
            })
        );
    }

    #[test]
    fn artifact_plan_rejects_a_synthetic_module_before_planning() {
        let bif_table = BifTable::new();
        let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
            .expect("committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(raw);

        assert_eq!(
            ArtifactModulePlan::new(&s3d_graph_module(), &key, &bif_table),
            Err(ArtifactPlanError::SyntheticSource)
        );
    }

    #[test]
    fn artifact_plan_is_canonical_and_closes_s3d_contexts_once() {
        let module = s3d_graph_module();
        let artifact = ArtifactKeyDigest::new([0x42; 32]);
        let bif_table = BifTable::new();
        let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4, 2]);
        let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);
        let complete = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);

        assert_eq!(forward, reverse);
        assert_eq!(forward, complete);
        assert!(complete.rejected_entries.is_empty());
        assert_eq!(complete.definitions.len(), 2);
        let head = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
        let callee = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
        assert_eq!(complete.definitions[&head].local_contexts, [callee]);
        assert!(complete.definitions[&head].catalog_entry);
        assert!(complete.definitions[&callee].catalog_entry);
        assert_eq!(
            complete.definitions[&head].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 2 }
        );
        assert_eq!(
            complete.definitions[&callee].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
        );
        assert!(complete.definitions.values().all(|definition| {
            definition.symbol
                == ArtifactFunctionSymbol::new(artifact, definition.identity).linker_name()
        }));
    }

    #[test]
    fn artifact_consumer_projection_is_value_only_canonical_and_closed() {
        let module = fused_pair_module();
        let artifact = ArtifactKeyDigest::new([0x43; 32]);
        let bif_table = BifTable::new();
        let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);
        let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);

        let forward =
            ArtifactConsumerPlan::from_plan(&forward).expect("closed plan must project exactly");
        let reverse = ArtifactConsumerPlan::from_plan(&reverse)
            .expect("root order must not affect projection");
        assert_eq!(forward, reverse);
        assert_eq!(forward.artifact_key.digest(), artifact);

        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
        assert_eq!(
            forward.definitions[&body].linkage,
            ArtifactConsumerLinkage::InternalBody
        );
        assert!(forward.definitions[&body].local_bindings.is_empty());
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedEntry);
            let definition = &forward.definitions[&identity];
            assert_eq!(definition.linkage, ArtifactConsumerLinkage::CatalogEntry);
            assert_eq!(
                definition.local_bindings,
                [ArtifactLocalBinding {
                    ordinal: 0,
                    target: body,
                }]
            );
            assert_eq!(
                definition.calling_convention,
                ArtifactCallConvention::Standard
            );
        }

        let mut malformed = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x44; 32]),
            &bif_table,
            [2],
        );
        let entry = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedEntry);
        malformed
            .definitions
            .get_mut(&entry)
            .expect("fused entry")
            .identity = body;
        assert!(matches!(
            ArtifactConsumerPlan::from_plan(&malformed),
            Err(ArtifactConsumerError::DefinitionIdentityMismatch {
                key,
                definition,
            }) if key == entry && definition == body
        ));

        malformed
            .definitions
            .get_mut(&entry)
            .expect("fused entry")
            .identity = entry;
        malformed.definitions.remove(&body);
        assert!(matches!(
            ArtifactConsumerPlan::from_plan(&malformed),
            Err(ArtifactConsumerError::UnresolvedLocalBinding {
                definition,
                target,
            }) if definition == entry && target == body
        ));
    }

    fn artifact_test_module() -> JITModule {
        JITModule::new(
            JITBuilder::new(cranelift_module::default_libcall_names()).expect("test JIT builder"),
        )
    }

    fn empty_bound_artifact_function(
        arena: &ArtifactModuleBindingArena,
        identity: NativeFunctionIdentity,
    ) -> Function {
        let bound = &arena.definitions[&identity];
        Function::with_name_signature(
            UserFuncName::user(0, bound.func_id.as_u32()),
            bound.signature.clone(),
        )
    }

    #[test]
    fn artifact_binding_arena_resolves_local_ids_and_accepts_only_bound_clif_imports() {
        let module = fused_pair_module();
        let artifact = ArtifactKeyDigest::new([0x45; 32]);
        let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [4, 2]);
        let projection = ArtifactConsumerPlan::from_plan(&graph).expect("fused graph must project");
        let mut backend = artifact_test_module();
        let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
            .expect("closed projection must bind");

        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
        let entry = NativeFunctionIdentity::new(4, NativeFunctionRole::FusedEntry);
        let body_id = arena.definitions[&body].func_id;
        let entry_binding = &arena.definitions[&entry];
        assert_eq!(entry_binding.local_bindings, [(0, body, body_id)]);
        assert_eq!(
            backend.declarations().get_function_decl(body_id).linkage,
            Linkage::Local
        );
        assert_eq!(
            backend
                .declarations()
                .get_function_decl(entry_binding.func_id)
                .linkage,
            Linkage::Export
        );

        let mut function = empty_bound_artifact_function(&arena, entry);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let frame = builder.block_params(block)[0];
        let code_ctx = builder.block_params(block)[1];
        let body_ref = backend.declare_func_in_func(body_id, builder.func);
        let call = builder.ins().call(body_ref, &[frame, code_ctx]);
        let status = builder.inst_results(call)[0];
        builder.ins().return_(&[status]);
        builder.finalize();

        arena
            .validate_completed_clif(entry, &function)
            .expect("the wrapper's one declared local edge is closed");

        let rogue_signature = main_sig(&backend, None);
        let rogue = backend
            .declare_function(
                "rogue_object_import",
                Linkage::Preemptible,
                &rogue_signature,
            )
            .expect("rogue declaration");
        let mut rogue_function = empty_bound_artifact_function(&arena, entry);
        backend.declare_func_in_func(rogue, &mut rogue_function);
        assert!(matches!(
            arena.validate_completed_clif(entry, &rogue_function),
            Err(ArtifactConsumerError::UnknownFunctionImport {
                definition,
                function_index,
            }) if definition == entry && function_index == rogue.as_u32()
        ));
    }

    #[test]
    fn artifact_import_validation_rejects_libcalls_and_foreign_namespaces() {
        let module = s3d_graph_module();
        let artifact = ArtifactKeyDigest::new([0x46; 32]);
        let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);
        let projection =
            ArtifactConsumerPlan::from_plan(&graph).expect("ordinary graph must project");
        let mut backend = artifact_test_module();
        let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
            .expect("ordinary graph must bind");
        let leaf = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);

        let mut libcall_function = empty_bound_artifact_function(&arena, leaf);
        let signature = libcall_function.import_signature(main_sig(&backend, None));
        libcall_function.import_function(cranelift_codegen::ir::ExtFuncData {
            name: ExternalName::LibCall(LibCall::Memcpy),
            signature,
            colocated: false,
            patchable: false,
        });
        assert!(matches!(
            arena.validate_completed_clif(leaf, &libcall_function),
            Err(ArtifactConsumerError::UnsupportedLibCall {
                definition,
                libcall: LibCall::Memcpy,
            }) if definition == leaf
        ));

        let mut foreign_function = empty_bound_artifact_function(&arena, leaf);
        let name = foreign_function
            .declare_imported_user_function(cranelift_codegen::ir::UserExternalName::new(7, 11));
        let signature = foreign_function.import_signature(main_sig(&backend, None));
        foreign_function.import_function(cranelift_codegen::ir::ExtFuncData {
            name: ExternalName::user(name),
            signature,
            colocated: false,
            patchable: false,
        });
        assert!(matches!(
            arena.validate_completed_clif(leaf, &foreign_function),
            Err(ArtifactConsumerError::UnsupportedUserNamespace {
                definition,
                namespace: 7,
                index: 11,
            }) if definition == leaf
        ));
    }

    #[test]
    fn complete_arith_module_object_is_exact_pic_elf_and_byte_deterministic() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
        assert!(plan.definitions.len() > 1);
        assert!(plan.definitions.values().all(|definition| {
            matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
        }));

        let backend = baseline_object_module(&key).expect("baseline object backend");
        assert!(backend.isa().flags().is_pic());
        assert!(backend.isa().flags().preserve_frame_pointers());
        assert!(!backend.isa().flags().unwind_info());
        assert!(!backend.isa().flags().use_colocated_libcalls());
        assert_eq!(backend.isa().flags().opt_level(), settings::OptLevel::Speed);

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("complete arithmetic module must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated complete arithmetic module must emit");
        assert_eq!(first, second);
        assert_eq!(first.manifest.artifact(), key.digest());
        assert_eq!(first.manifest.key(), &key);
        assert_eq!(
            first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>(),
            plan.definitions.keys().copied().collect::<Vec<_>>()
        );
        assert_eq!(
            first.manifest.rejected_entries(),
            graph.rejected_entries.iter().copied().collect::<Vec<_>>()
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("manifest must bind the finished object exactly");

        let file = object::File::parse(first.object.as_slice()).expect("emitted ELF must parse");
        assert_eq!(file.format(), object::BinaryFormat::Elf);
        assert_eq!(file.architecture(), object::Architecture::X86_64);
        assert!(file.is_little_endian());
        assert!(file.is_64());
        assert_eq!(file.kind(), object::ObjectKind::Relocatable);
        for definition in plan.definitions.values() {
            let symbol = file
                .symbol_by_name(&definition.symbol)
                .expect("every planned artifact symbol");
            assert!(symbol.is_definition());
            assert_eq!(symbol.kind(), SymbolKind::Text);
            assert_eq!(symbol.scope(), SymbolScope::Dynamic);
        }
        assert!(
            file.sections()
                .filter(|section| section.kind() == SectionKind::Text)
                .any(|section| section.name() == Ok(".text.subsection")),
            "per-function object policy must retain a dedicated text subsection"
        );
    }

    #[test]
    fn real_mutual_recursion_product_records_exact_local_relocations() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("rec_mutual", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mutual-recursion fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("mutual-recursion plan must project");
        assert!(
            plan.definitions
                .values()
                .any(|definition| !definition.local_bindings.is_empty()),
            "the real recursive fixture must retain a local native edge"
        );

        let product = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("material-free recursive fixture must produce one closed artifact");
        assert!(!product.manifest.relocations().is_empty());
        for definition in product.manifest.definitions() {
            assert!(definition.code_size() > 0);
            assert!(definition.materials().is_empty());
            assert_eq!(
                definition.local_contexts(),
                plan.definitions[&definition.identity()]
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect::<Vec<_>>()
            );
        }
        let file = object::File::parse(product.object.as_slice()).expect("product ELF must parse");
        for relocation in product.manifest.relocations() {
            let source_definition = product
                .manifest
                .definitions()
                .iter()
                .find(|definition| definition.identity() == relocation.source())
                .expect("relocation source definition");
            assert!(
                source_definition
                    .local_contexts()
                    .contains(&relocation.target()),
                "actual relocation must target a declared context binding"
            );
            let source_name =
                ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.source())
                    .linker_name();
            let source = file
                .symbol_by_name(&source_name)
                .expect("relocation source symbol");
            let section = file
                .section_by_index(source.section_index().expect("source text section"))
                .expect("source section must exist");
            let section_offset = source
                .address()
                .checked_add(relocation.offset())
                .expect("definition-relative relocation offset must fit");
            assert!(relocation.offset() < source.size());
            let (_, object_relocation) = section
                .relocations()
                .find(|(offset, _)| *offset == section_offset)
                .expect("manifest offset must resolve within the source definition");
            let RelocationTarget::Symbol(target_index) = object_relocation.target() else {
                panic!("reviewed relocation must target a symbol");
            };
            let target = file
                .symbol_by_index(target_index)
                .expect("relocation target symbol");
            let expected_target =
                ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.target())
                    .linker_name();
            assert_eq!(target.name(), Ok(expected_target.as_str()));
        }
        product
            .manifest
            .validate_object(&product.object)
            .expect("manifest must retain exact recursive object identity");
    }

    #[test]
    fn real_literal_materials_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("bignum_literal", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("literal fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("literal plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("literal-bearing product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated literal-bearing product must emit");
        assert_eq!(first, second);

        let file = object::File::parse(first.object.as_slice()).expect("finished object");
        let mut material_count = 0;
        for definition in first.manifest.definitions() {
            for (ordinal, material) in definition.materials().iter().enumerate() {
                material_count += 1;
                assert_eq!(material.kind(), ArtifactMaterialKind::LiteralEtf);
                let symbol_name = material.linker_name(
                    first.manifest.artifact(),
                    definition.identity(),
                    u32::try_from(ordinal).expect("material ordinal"),
                );
                let symbol = file
                    .symbol_by_name(&symbol_name)
                    .expect("manifested material symbol");
                assert!(symbol.is_global());
                assert_eq!(symbol.scope(), SymbolScope::Dynamic);
                let section = file
                    .section_by_index(symbol.section_index().expect("material section"))
                    .expect("material section");
                let offset =
                    usize::try_from(symbol.address() - section.address()).expect("material offset");
                let size = usize::try_from(symbol.size()).expect("material size");
                let bytes = &section.data().expect("material section bytes")[offset..offset + size];
                material
                    .validate_bytes(bytes)
                    .expect("manifest identity must cover exact object bytes");
            }
        }
        assert!(material_count > 0);
        first
            .manifest
            .validate_object(&first.object)
            .expect("literal product object identity");
    }

    #[test]
    fn real_operand_encodings_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mixed material fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("mixed material plan must project");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("operand-bearing product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated operand-bearing product must emit");
        assert_eq!(first, second);

        let kinds = first
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .map(|material| material.kind())
            .collect::<Vec<_>>();
        assert!(kinds.contains(&ArtifactMaterialKind::OperandEncoding));
        assert!(
            kinds.iter().all(|kind| matches!(
                kind,
                ArtifactMaterialKind::LiteralEtf | ArtifactMaterialKind::OperandEncoding
            )),
            "the real fixture must exercise only represented material families"
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("operand product object identity");
    }

    #[test]
    fn real_bit_syntax_materials_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("bin_match", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("bit-syntax fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("bit-syntax plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("bit-syntax product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated bit-syntax product must emit");
        assert_eq!(first, second);
        assert!(
            first
                .manifest
                .definitions()
                .iter()
                .flat_map(|definition| definition.materials())
                .any(|material| material.kind() == ArtifactMaterialKind::BitSyntaxCommands)
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("bit-syntax product object identity");
    }

    #[test]
    fn production_static_emission_seam_returns_one_exact_product() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("bin_match", &bif_table);
        let fixture_key = persistent_test_key(module.metadata.source_identity);
        let key = static_artifact_key(
            module.metadata.source_identity,
            fixture_key.dimensions().runtime.clone(),
        )
        .expect("raw fixture admits the production static key");
        assert_eq!(key.dimensions().compiler.version, cranelift_object::VERSION);
        assert_eq!(
            key.dimensions().schemas.manifest,
            ARTIFACT_MANIFEST_ENCODING_VERSION
        );

        let first = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("production static emission")
            .expect("bit-syntax fixture has admitted definitions");
        let second = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("repeated production static emission")
            .expect("bit-syntax fixture has admitted definitions");
        assert_eq!(first, second);
        first
            .manifest()
            .validate_object(first.object())
            .expect("public product halves must retain exact identity");

        let (object, manifest) = second.into_parts();
        assert_eq!(manifest.object().byte_len(), object.len() as u64);
        manifest
            .validate_object(&object)
            .expect("consuming the product preserves its exact contract");

        let foreign_source = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("foreign real fixture must parse")
            .source_identity;
        let foreign_key = persistent_test_key(foreign_source);
        let error = emit_static_module_artifact(&module, &foreign_key, &bif_table)
            .expect_err("a key for different raw BEAM bytes must fail closed");
        assert!(
            error
                .to_string()
                .contains("artifact key BEAM identity does not match"),
            "public error must preserve the exact source mismatch: {error}"
        );
    }

    #[test]
    fn real_select_cases_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("select_arity_test", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("select-case fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("select-case plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("select-case product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated select-case product must emit");
        assert_eq!(first, second);

        let kinds = first
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .map(|material| material.kind())
            .collect::<Vec<_>>();
        assert!(kinds.contains(&ArtifactMaterialKind::SelectCases));
        assert!(
            kinds.iter().all(|kind| matches!(
                kind,
                ArtifactMaterialKind::LiteralEtf | ArtifactMaterialKind::SelectCases
            )),
            "the real fixture must exercise only represented material families"
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("select-case product object identity");
    }

    #[test]
    fn complete_product_emission_consumes_every_canonical_recipe_shape() {
        let bif_table = BifTable::new();
        let cases = vec![
            ("ordinary local graph", s3d_graph_module(), vec![2, 4]),
            (
                "single-member fused call",
                recursion_callout_module(),
                vec![2, 4],
            ),
            (
                "shared fused body and wrappers",
                fused_pair_module(),
                vec![2, 4],
            ),
            (
                "fused tail bodies",
                tail_cycle_module("artifact_object_fused_tail", &[2, 4]),
                vec![2, 4],
            ),
            (
                "tail bodies and wrappers",
                tail_cycle_module("artifact_object_tail_wrappers", &[2, 4, 6]),
                vec![2, 4, 6],
            ),
            (
                "ordinary recursion bodies",
                non_fused_non_tail_cycle_module(),
                vec![2, 4],
            ),
        ];
        let mut recipes = BTreeSet::new();

        for (name, module, roots) in cases {
            let (plan, first) = emit_test_artifact_graph(&module, roots.clone(), &bif_table);
            let (_, second) = emit_test_artifact_graph(&module, roots, &bif_table);
            for definition in plan.definitions.values() {
                recipes.insert(match definition.recipe {
                    ArtifactEmissionRecipe::Ordinary { .. } => "ordinary",
                    ArtifactEmissionRecipe::ListFilterRemNeZero { .. } => "list-filter",
                    ArtifactEmissionRecipe::RecursionBody { .. } => "recursion",
                    ArtifactEmissionRecipe::TailEntryWrapper { .. } => "tail-wrapper",
                    ArtifactEmissionRecipe::FusedCall { .. } => "fused-call",
                    ArtifactEmissionRecipe::FusedSharedBody { .. } => "fused-body",
                    ArtifactEmissionRecipe::FusedEntryWrapper { .. } => "fused-wrapper",
                    ArtifactEmissionRecipe::FusedTail { .. } => "fused-tail",
                });
            }
            assert_eq!(first, second, "{name} object determinism");
            assert_eq!(
                first
                    .manifest
                    .definitions()
                    .iter()
                    .map(|definition| definition.identity())
                    .collect::<Vec<_>>(),
                plan.definitions.keys().copied().collect::<Vec<_>>(),
                "{name} complete definition inventory"
            );
            for definition in first.manifest.definitions() {
                let expected_contexts = plan.definitions[&definition.identity()]
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect::<Vec<_>>();
                assert!(
                    definition.local_contexts() == expected_contexts,
                    "{name} must preserve the complete dense context inventory"
                );
            }
            let inspected = inspect_artifact_module_object(&first.object, &plan, &BTreeMap::new())
                .expect("finished object must pass exact inspection");
            assert_eq!(
                first.manifest.relocations(),
                inspected.relocations,
                "{name} manifest must record every actual ELF relocation exactly"
            );
            for relocation in first.manifest.relocations() {
                let source = first
                    .manifest
                    .definitions()
                    .iter()
                    .find(|definition| definition.identity() == relocation.source())
                    .expect("relocation source definition");
                assert!(
                    source.local_contexts().contains(&relocation.target()),
                    "{name} actual relocation must target a declared context binding"
                );
            }
        }

        let sieve = lowered_fixture_module("sieve", &bif_table);
        let key = persistent_test_key(sieve.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&sieve, &key, &bif_table).expect("sieve must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("sieve plan must project exactly");
        let first = emit_artifact_module_product(&plan, &sieve, &bif_table)
            .expect("complete sieve object must emit");
        let second = emit_artifact_module_product(&plan, &sieve, &bif_table)
            .expect("repeated complete sieve object must emit");
        assert_eq!(first, second);
        assert_eq!(
            first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>(),
            plan.definitions.keys().copied().collect::<Vec<_>>()
        );
        for definition in plan.definitions.values() {
            if matches!(
                definition.recipe,
                ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
            ) {
                recipes.insert("list-filter");
            }
        }

        assert_eq!(
            recipes,
            BTreeSet::from([
                "ordinary",
                "list-filter",
                "recursion",
                "tail-wrapper",
                "fused-call",
                "fused-body",
                "fused-wrapper",
                "fused-tail",
            ])
        );
    }

    #[test]
    fn finished_object_rejects_a_defined_but_unbound_local_relocation() {
        let bif_table = BifTable::new();
        let module = fused_pair_module();
        let (mut plan, object) = emit_test_artifact_graph(&module, [2, 4], &bif_table);
        assert!(
            plan.definitions
                .values()
                .any(|definition| !definition.local_bindings.is_empty())
        );
        for definition in plan.definitions.values_mut() {
            definition.local_bindings.clear();
        }

        assert!(matches!(
            inspect_artifact_module_object(&object.object, &plan, &BTreeMap::new()),
            Err(ArtifactObjectError::UnboundLocalRelocation { .. })
        ));
    }

    #[test]
    fn artifact_module_object_rejects_every_unaccepted_target_dimension_before_codegen() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let accepted_key = persistent_test_key(module.metadata.source_identity);
        let changed_targets = [
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.triple = "aarch64-unknown-linux-gnu".to_owned();
                (
                    target,
                    UnsupportedTarget::Triple("aarch64-unknown-linux-gnu".to_owned()),
                )
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.object_format = ObjectFormat::MachO;
                (target, UnsupportedTarget::ObjectFormat(ObjectFormat::MachO))
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.endianness = Endianness::Big;
                (target, UnsupportedTarget::Endianness(Endianness::Big))
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.pointer_width = 32;
                (target, UnsupportedTarget::PointerWidth(32))
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                let profile = CpuProfile::Native {
                    cpu_name: "test-cpu".to_owned(),
                };
                target.cpu_profile = profile.clone();
                (target, UnsupportedTarget::CpuProfile(profile))
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                let flags = BTreeMap::from([("has_sse3".to_owned(), "true".to_owned())]);
                target.isa_flags = flags.clone();
                (target, UnsupportedTarget::IsaFlags(flags))
            },
        ];
        let mut digests = BTreeSet::from([accepted_key.digest()]);

        for (target, expected) in changed_targets {
            let key = persistent_test_key_for_target(module.metadata.source_identity, target);
            assert!(
                digests.insert(key.digest()),
                "each exact target dimension must produce a distinct persistent identity"
            );
            let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
                .expect("arith must plan exactly");
            let plan =
                ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
            match emit_artifact_module_product(&plan, &module, &bif_table) {
                Err(ArtifactObjectError::UnsupportedTarget(actual)) => {
                    assert_eq!(actual, expected);
                }
                result => panic!("object adapter must reject {expected}: {result:?}"),
            }
            let error = emit_static_module_artifact(&module, &key, &bif_table)
                .expect_err("the public production seam must reject an unaccepted target");
            assert!(
                error.to_string().contains(&expected.to_string()),
                "public error must preserve target rejection {expected}: {error}"
            );
        }
    }

    #[test]
    fn persistent_object_entry_rejects_a_digest_only_test_plan() {
        let bif_table = BifTable::new();
        let module = s3d_graph_module();
        let graph = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x77; 32]),
            &bif_table,
            [2, 4],
        );
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");

        assert!(matches!(
            emit_artifact_module_product(&plan, &module, &bif_table),
            Err(ArtifactObjectError::NonPersistentPlan)
        ));
    }

    #[test]
    fn final_object_inspection_rejects_machine_import_relocations() {
        use cranelift_module::Linkage as ClLink;

        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
        let definition = plan
            .definitions
            .values()
            .find(|definition| {
                matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
                    && definition.local_bindings.is_empty()
            })
            .expect("arith must contain an ordinary leaf");

        let mut backend = baseline_object_module(&key).expect("baseline object backend");
        let signature = main_sig(&backend, None);
        let imported = backend
            .declare_function("forbidden_machine_import", ClLink::Import, &signature)
            .expect("test import");
        let function_id = backend
            .declare_function(&definition.symbol, Linkage::Export, &signature)
            .expect("test definition");
        let mut context = Context::new();
        context.func =
            Function::with_name_signature(UserFuncName::user(0, function_id.as_u32()), signature);
        let imported_ref = backend.declare_func_in_func(imported, &mut context.func);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let arguments = builder.block_params(block).to_vec();
        let call = builder.ins().call(imported_ref, &arguments);
        let status = builder.inst_results(call)[0];
        builder.ins().return_(&[status]);
        builder.finalize();
        backend
            .define_function(function_id, &mut context)
            .expect("test definition must compile");
        let bytes = backend.finish().emit().expect("test object");

        let file = object::File::parse(bytes.as_slice()).expect("test object must parse");
        let import_index = file
            .symbol_by_name("forbidden_machine_import")
            .expect("test import symbol")
            .index();
        assert!(
            file.sections().any(|section| {
                section.relocations().any(|(_, relocation)| {
                    relocation.target() == RelocationTarget::Symbol(import_index)
                })
            }),
            "the final machine object must contain the import relocation under test"
        );
        assert!(matches!(
            inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new()),
            Err(ArtifactObjectError::UndefinedSymbol { symbol })
                if symbol == "forbidden_machine_import"
        ));
    }

    #[test]
    fn artifact_plan_closes_recursion_callout_with_resolved_catalog_identity() {
        let module = recursion_callout_module();
        let artifact = ArtifactKeyDigest::new([0x24; 32]);
        let plan = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);

        assert!(plan.rejected_entries.is_empty());
        let callout = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
        let loop_entry = plan
            .definitions
            .values()
            .find(|definition| definition.identity.entry_label() == 2 && definition.catalog_entry)
            .expect("recursion loop must have one canonical catalog entry");
        assert_eq!(loop_entry.local_contexts, [callout]);
        assert_eq!(
            plan.definitions
                .keys()
                .filter(|identity| identity.entry_label() == 4)
                .count(),
            1,
            "the nonmember callout is one closed per-module definition"
        );
        assert!(plan.definitions[&callout].catalog_entry);
        assert_eq!(
            plan.definitions[&callout].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
        );
        assert_eq!(
            loop_entry.recipe,
            ArtifactEmissionRecipe::FusedCall {
                members: vec![2],
                selected_entry: 2,
            }
        );
    }

    #[test]
    fn artifact_plan_rejects_a_non_single_shot_recursion_callout() {
        let module = recursion_with_yielding_callout_module();
        let plan = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x25; 32]),
            &BifTable::new(),
            [2, 4],
        );

        assert!(plan.rejected_entries.contains(&2));
        assert!(
            !plan
                .definitions
                .keys()
                .any(|identity| identity.entry_label() == 2)
        );
    }

    #[test]
    fn fused_plan_and_shared_clif_are_head_order_independent() {
        let module = fused_pair_module();
        let artifact = ArtifactKeyDigest::new([0x66; 32]);
        let bif_table = BifTable::new();
        let left_first = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);
        let right_first = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);
        assert_eq!(left_first, right_first);
        assert!(left_first.rejected_entries.is_empty());
        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
        assert!(!left_first.definitions[&body].catalog_entry);
        assert_eq!(
            left_first.definitions[&body].recipe,
            ArtifactEmissionRecipe::FusedSharedBody {
                members: vec![2, 4],
            }
        );
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedEntry);
            assert_eq!(left_first.definitions[&identity].local_contexts, [body]);
            assert_eq!(
                left_first.definitions[&identity].recipe,
                ArtifactEmissionRecipe::FusedEntryWrapper {
                    entry_label: entry,
                    body,
                }
            );
        }

        let left_clif = capture_compile(&module, 2);
        let repeated_clif = capture_compile(&module, 2);
        assert_eq!(left_clif, repeated_clif);
        assert_eq!(left_clif.len(), 3, "shared body plus two entry wrappers");
    }

    #[test]
    fn artifact_recipes_cover_non_fused_and_fused_tail_cycles() {
        let artifact = ArtifactKeyDigest::new([0x67; 32]);
        let bif_table = BifTable::new();

        let fused_tail = ArtifactModulePlan::from_roots(
            &tail_cycle_module("artifact_fused_tail", &[2, 4]),
            artifact,
            &bif_table,
            [4, 2],
        );
        assert!(fused_tail.rejected_entries.is_empty());
        assert_eq!(fused_tail.definitions.len(), 2);
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedTail);
            assert_eq!(
                fused_tail.definitions[&identity].recipe,
                ArtifactEmissionRecipe::FusedTail {
                    members: vec![2, 4],
                    selected_entry: entry,
                }
            );
        }

        let tail = ArtifactModulePlan::from_roots(
            &tail_cycle_module("artifact_tail_wrappers", &[2, 4, 6]),
            artifact,
            &bif_table,
            [6, 2, 4],
        );
        assert!(tail.rejected_entries.is_empty());
        assert_eq!(tail.definitions.len(), 6);
        for entry in [2, 4, 6] {
            let body = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailBody);
            let wrapper = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailEntry);
            assert_eq!(
                tail.definitions[&body].recipe,
                ArtifactEmissionRecipe::RecursionBody {
                    members: vec![2, 4, 6],
                    selected_entry: entry,
                    calling_convention: ArtifactCallConvention::Tail,
                }
            );
            assert_eq!(
                tail.definitions[&wrapper].recipe,
                ArtifactEmissionRecipe::TailEntryWrapper { body }
            );
        }

        let non_fused = ArtifactModulePlan::from_roots(
            &non_fused_non_tail_cycle_module(),
            artifact,
            &bif_table,
            [4, 2],
        );
        assert!(non_fused.rejected_entries.is_empty());
        assert_eq!(non_fused.definitions.len(), 2);
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::Entry);
            assert_eq!(
                non_fused.definitions[&identity].recipe,
                ArtifactEmissionRecipe::RecursionBody {
                    members: vec![2, 4],
                    selected_entry: entry,
                    calling_convention: ArtifactCallConvention::Standard,
                }
            );
        }
    }

    #[test]
    fn artifact_plan_records_the_list_filter_specialization_before_scc_analysis() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("sieve", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let plan =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("sieve must plan exactly");

        let specialized = plan
            .definitions
            .values()
            .find(|definition| {
                matches!(
                    definition.recipe,
                    ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
                )
            })
            .expect("sieve must retain the same list-filter specialization as the live JIT");
        let ArtifactEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } = specialized.recipe
        else {
            unreachable!("matched specialization above");
        };
        assert_eq!(specialized.identity.entry_label(), entry_label);
        assert_ne!(cost_pack, 0);

        let definitions = capture_compile(&module, entry_label);
        assert_eq!(
            definitions.len(),
            1,
            "the recipe and live JIT must both select one specialized definition"
        );
    }

    #[test]
    fn shared_clif_definition_counts_match_recipe_graphs_for_initial_shapes() {
        let shapes = vec![
            ("S3d closed graph", s3d_graph_module(), 2, 2usize),
            (
                "SCC nonmember callout",
                recursion_callout_module(),
                2,
                2usize,
            ),
            ("shared fused SCC", fused_pair_module(), 2, 3usize),
            (
                "non-fused non-tail SCC",
                non_fused_non_tail_cycle_module(),
                2,
                2usize,
            ),
        ];

        let tail_module = lowered_fixture_module("jit_tailchain", &BifTable::new());
        let tail_plan = ArtifactModulePlan::from_roots(
            &tail_module,
            ArtifactKeyDigest::new([0x69; 32]),
            &BifTable::new(),
            tail_module
                .functions
                .iter()
                .map(|function| function.entry.0),
        );
        let tail_entry = tail_plan
            .definitions
            .values()
            .find_map(|definition| match definition.recipe {
                ArtifactEmissionRecipe::FusedTail { selected_entry, .. } => Some(selected_entry),
                _ => None,
            })
            .expect("the committed tailchain fixture must retain a fused-tail recipe");
        for (name, module, entry, expected_definitions) in shapes {
            let plan = ArtifactModulePlan::from_roots(
                &module,
                ArtifactKeyDigest::new([0x68; 32]),
                &BifTable::new(),
                [entry],
            );
            assert!(plan.rejected_entries.is_empty(), "{name} recipe graph");
            let first = capture_compile(&module, entry);
            let second = capture_compile(&module, entry);
            assert_eq!(
                first, second,
                "{name} CLIF changed across identical lowering"
            );
            assert_eq!(first.len(), expected_definitions, "{name} definition graph");
            assert_eq!(
                first.len(),
                plan.definitions.len(),
                "{name} recipe graph and shared CLIF must have the same definition count"
            );
            assert!(first.iter().all(|definition| !definition.is_empty()));
        }

        let tail_plan = ArtifactModulePlan::from_roots(
            &tail_module,
            ArtifactKeyDigest::new([0x6a; 32]),
            &BifTable::new(),
            [tail_entry],
        );
        assert!(
            tail_plan.rejected_entries.is_empty(),
            "real fused-tail SCC recipe graph"
        );
        let tail_clif = capture_compile(&tail_module, tail_entry);
        assert_eq!(tail_clif.len(), 2, "real fused-tail SCC definition graph");
        assert_eq!(
            tail_clif.len(),
            tail_plan.definitions.len(),
            "real fused-tail SCC recipe graph and shared CLIF must have the same definition count"
        );
        assert!(tail_clif.iter().all(|definition| !definition.is_empty()));
    }

    #[cfg(feature = "unsafe-jit")]
    fn constant_module(
        module_name: AtomIndex,
        function_name: AtomIndex,
        value: i64,
    ) -> DreamModule {
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_name.clone(),
                function: function_name.clone(),
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(lit(Term::int(value))),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        offsets.insert(Label(1), 0);
        offsets.insert(Label(2), 2);
        DreamModule::with_defaults(
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(2),
            }],
            instructions,
            offsets,
        )
    }

    #[cfg(feature = "unsafe-jit")]
    fn ext_tail_caller_module(
        module_name: AtomIndex,
        function_name: AtomIndex,
        target_module: AtomIndex,
        target_function: AtomIndex,
    ) -> DreamModule {
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_name.clone(),
                function: function_name.clone(),
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::CallExtOnly {
                arity: 0,
                dest: dreamvm_ir::ExtFunc {
                    module: target_module,
                    function: target_function,
                    arity: 0,
                    bif_slot: None,
                },
            },
        ];
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        offsets.insert(Label(1), 0);
        offsets.insert(Label(2), 2);
        DreamModule::with_defaults(
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(2),
            }],
            instructions,
            offsets,
        )
    }

    #[test]
    fn ext_slot_ordinals_follow_first_ir_encounter() {
        let module_b = atom_index("ordinal_b");
        let function_b = atom_index("fb");
        let module_a = atom_index("ordinal_a");
        let function_a = atom_index("fa");
        let dest_b = dreamvm_ir::ExtFunc {
            module: module_b.clone(),
            function: function_b.clone(),
            arity: 0,
            bif_slot: None,
        };
        let dest_a = dreamvm_ir::ExtFunc {
            module: module_a.clone(),
            function: function_a.clone(),
            arity: 0,
            bif_slot: None,
        };
        let instructions = vec![
            Instruction::CallExt {
                arity: 0,
                dest: dest_b.clone(),
            },
            Instruction::CallExt {
                arity: 0,
                dest: dest_a,
            },
            Instruction::CallExtOnly {
                arity: 0,
                dest: dest_b,
            },
        ];
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let mut dispatch = DispatchTable::default();
        let ExtPlan::Admitted(plan) = plan_ext_caller(
            &instructions,
            &ExtView::new(),
            &BifTable::new(),
            &epoch,
            &mut dispatch,
        ) else {
            panic!("plain external calls must be admitted");
        };

        assert_eq!(
            plan.slot_order,
            vec![
                dispatch_key(&module_b, &function_b, 0),
                dispatch_key(&module_a, &function_a, 0),
            ]
        );
        assert_eq!(plan.slot_ordinal(&plan.slot_order[0]), Some(0));
        assert_eq!(plan.slot_ordinal(&plan.slot_order[1]), Some(1));
        assert_eq!(plan.slots.len(), 2, "a repeated target shares its ordinal");
    }

    #[test]
    fn native_local_callee_uses_its_own_material_context() {
        let module_name = atom_index("local_context_module");
        let head = atom_index("head");
        let leaf = atom_index("leaf");
        let mut instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_name.clone(),
                function: head.clone(),
                arity: 1,
            },
            Instruction::Label { n: 2 },
            Instruction::Call {
                arity: 1,
                label: Label(4),
            },
            Instruction::Call {
                arity: 1,
                label: Label(4),
            },
        ];
        instructions.extend([
            Instruction::Return,
            Instruction::Label { n: 3 },
            Instruction::FuncInfo {
                module: module_name.clone(),
                function: leaf.clone(),
                arity: 1,
            },
            Instruction::Label { n: 4 },
        ]);
        instructions.extend((0..130).map(|_| Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        }));
        instructions.extend([
            Instruction::PutList {
                head: Operand::Register(Register::X(0)),
                tail: Operand::Literal(lit(Term::nil())),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        for (index, instruction) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instruction {
                offsets.insert(Label(*n), index);
            }
        }
        let module = DreamModule::with_defaults(
            module_name,
            vec![
                FunctionIr {
                    name: head.clone(),
                    arity: 1,
                    entry: Label(2),
                },
                FunctionIr {
                    name: leaf,
                    arity: 1,
                    entry: Label(4),
                },
            ],
            instructions,
            offsets,
        );
        let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).unwrap();
        let compiled = compiler.compile_function(&module, head, 1).unwrap();

        assert_eq!(compiled._native_callees.len(), 1);
        let callee = &compiled._native_callees[0];
        assert_eq!(compiled.code_binding.local_contexts_for_test().len(), 1);
        assert_eq!(
            compiled.code_binding.local_contexts_for_test()[0],
            callee.code_binding.code_ctx() as usize
        );
        assert_eq!(compiled.code_binding.material_count_for_test(), 0);
        assert!(callee.code_binding.material_count_for_test() > 0);
        assert_ne!(
            compiled.code_binding.code_ctx(),
            callee.code_binding.code_ctx()
        );
    }

    #[cfg(feature = "unsafe-jit")]
    static ABI_ENTRY_OBSERVATIONS: AtomicU32 = AtomicU32::new(0);

    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    unsafe extern "C" fn observe_native_entry_abi(
        frame: *mut NativeFrame,
        code: *const CodeCtx,
    ) -> u64 {
        // SAFETY: this probe is invoked only by `execute_jit_in_epoch`, which
        // constructed the frame and supplied a binding-validated code context
        // with both allocations live for the native call.
        let frame = unsafe { &*frame.cast::<JitFrame>() };
        // SAFETY: same live entry contract as above.
        let code = unsafe { &*code.cast::<JitCodeCtx>() };
        let mut observations = 0;
        if frame
            .header
            .check(AbiRequirement {
                kind: AbiKind::NATIVE_FRAME,
                minimum_version: NATIVE_ABI_VERSION,
                minimum_layout: AbiLayout::of::<JitFrame>(),
            })
            .is_ok()
            && code
                .header
                .check(AbiRequirement {
                    kind: AbiKind::CODE_CTX,
                    minimum_version: NATIVE_ABI_VERSION,
                    minimum_layout: AbiLayout::of::<JitCodeCtx>(),
                })
                .is_ok()
        {
            observations |= 1;
        }
        if !frame.bif_table.is_null()
            && !frame.module.is_null()
            && !frame.call_stack.is_null()
            && !frame.unwind.is_null()
        {
            observations |= 2;
        }
        if frame.entry_label == 77 && frame.cont_len == 4 {
            // SAFETY: `cont_stack[..cont_len]` is initialized by the resume seam.
            let stack = unsafe { std::slice::from_raw_parts(frame.cont_stack, frame.cont_len) };
            if stack == [11, 22, 33, 44] {
                observations |= 4;
            }
        }
        ABI_ENTRY_OBSERVATIONS.store(observations, Ordering::Relaxed);
        u64::from(JITFRAME_OK)
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn native_entry_receives_abi_headed_frame_direct_code_context_and_resume_state() {
        ABI_ENTRY_OBSERVATIONS.store(0, Ordering::Relaxed);
        let bif_table = BifTable::new();
        let function = atom_index("resume_probe");
        let module = constant_module(atom_index("abi_probe"), function.clone(), 1);
        let resume = NativeRecursionYieldState {
            function: function.clone(),
            arity: 0,
            target_label: 77,
            pending_cont_id: 33,
            current_x0: 55,
            current_y0: 44,
            current_y_len: 1,
            current_resume_ip: 9,
            cont_stack: vec![11, 22],
        };
        let mut x_regs = vec![Term::nil(); X_REG_COUNT];
        let mut fcalls = 4_000;

        let outcome = execute_jit(
            observe_native_entry_abi as *const () as *const u8,
            function,
            0,
            &module,
            None,
            &mut x_regs,
            &bif_table,
            &mut fcalls,
            false,
            true,
            Some(&resume),
            None,
        );

        match outcome {
            LeafJitOutcome::Ran(Ok(value)) => assert_eq!(value, Term::int(55)),
            _ => panic!("ABI probe must complete as a native entry"),
        }
        assert_eq!(
            ABI_ENTRY_OBSERVATIONS.load(Ordering::Relaxed),
            0b111,
            "entry must receive direct checked frame/code layouts and reconstructed resume scratch"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn compiled_ext_caller_observes_a_rebound_code_binding() {
        let bif_table = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("JitCompiler::new");
        let target_module = atom_index("rebound_target");
        let target_function = atom_index("value");
        let first_module = constant_module(target_module.clone(), target_function.clone(), 42);
        let second_module = constant_module(target_module.clone(), target_function.clone(), 7);
        let first = compiler
            .compile_function(&first_module, target_function.clone(), 0)
            .expect("compile first target");
        let second = compiler
            .compile_function(&second_module, target_function.clone(), 0)
            .expect("compile rebound target");
        assert!(first.ext_callable && second.ext_callable);

        let caller_name = atom_index("call");
        let caller_module = ext_tail_caller_module(
            atom_index("rebound_caller"),
            caller_name.clone(),
            target_module.clone(),
            target_function.clone(),
        );
        let key = dispatch_key(&target_module, &target_function, 0);
        let first_epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let mut first_dispatch = DispatchTable::default();
        let mut ext_view = ExtView::new();
        ext_view.insert(
            key.clone(),
            ExtTargetView::new(true).with_code_ptr(first.code_ptr),
        );
        let caller = compiler
            .compile_function_with_ext(
                &caller_module,
                caller_name.clone(),
                0,
                &ext_view,
                &first_epoch,
                &mut first_dispatch,
            )
            .expect("compile ext caller");
        // Make the original binding observably stale. The rebound execution
        // must read the replacement epoch (still zero), not this bumped one.
        first_epoch.bump();

        let rebound_epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let mut rebound_dispatch = DispatchTable::default();
        let rebound_slot = rebound_dispatch.slot(&key, rebound_epoch.load());
        let rebound = CodeBinding::new(Some(Arc::clone(&rebound_epoch)), vec![rebound_slot]);
        assert_ne!(
            rebound.code_ctx().cast::<CodeCtx>(),
            second
                .native_target
                .as_deref()
                .expect("unsafe compile has native target")
                .target
                .code_ctx,
            "caller and callee must execute with distinct code contexts",
        );
        rebound_dispatch
            .get(&key)
            .expect("rebound slot")
            .install(second.code_ptr, rebound_epoch.load());

        let mut x_regs = vec![Term::nil(); X_REG_COUNT];
        let mut fcalls = 4_000;
        let outcome = execute_jit_in_epoch(
            NativeCodeHandle {
                code_ptr: caller.code_ptr,
                code_ctx: rebound.code_ctx(),
            },
            caller_name,
            0,
            &caller_module,
            None,
            &mut x_regs,
            bif_table.as_ref(),
            None,
            &mut fcalls,
            true,
            false,
            None,
            None,
            Some(&rebound_epoch),
        );

        match outcome {
            LeafJitOutcome::Ran(Ok(value)) => assert_eq!(value, Term::int(7)),
            _ => panic!("rebound caller must run through the replacement slot"),
        }

        // Republish an instrumented target whose context differs from the
        // caller's and prove the generated indirect call passes the context
        // loaded from the same NativeTarget descriptor as its entry.
        let probe_binding = Arc::new(CodeBinding::inert());
        let probe_ctx = probe_binding.code_ctx().cast::<CodeCtx>();
        let probe_target = Arc::new(PublishedNativeTarget::new(
            NativeTarget {
                entry: observe_ext_code_ctx,
                code_ctx: probe_ctx,
            },
            probe_binding,
        ));
        rebound_dispatch
            .get(&key)
            .expect("rebound slot")
            .install_target(probe_target, rebound_epoch.load());
        OBSERVED_EXT_CODE_CTX.store(0, Ordering::SeqCst);
        x_regs.fill(Term::nil());
        fcalls = 4_000;
        let outcome = execute_jit_in_epoch(
            NativeCodeHandle {
                code_ptr: caller.code_ptr,
                code_ctx: rebound.code_ctx(),
            },
            atom_index("call"),
            0,
            &caller_module,
            None,
            &mut x_regs,
            bif_table.as_ref(),
            None,
            &mut fcalls,
            true,
            false,
            None,
            None,
            Some(&rebound_epoch),
        );
        assert!(matches!(outcome, LeafJitOutcome::NotCompiled));
        assert_eq!(
            OBSERVED_EXT_CODE_CTX.load(Ordering::SeqCst),
            probe_ctx as usize
        );
    }

    #[test]
    fn jit_namespaces_keep_same_function_recompilation_distinct() {
        let mut module = JITModule::new(
            JITBuilder::new(cranelift_module::default_libcall_names()).expect("JIT builder"),
        );
        let function = FunctionIr {
            name: atom_index("quote/fun?'λ"),
            arity: 2,
            entry: Label(0x1020_3040),
        };

        let first = declare_jit_function(
            &mut module,
            JitSymbolNamespace::fresh(),
            &function,
            NativeFunctionRole::Entry,
            None,
        )
        .expect("first declaration");
        let second = declare_jit_function(
            &mut module,
            JitSymbolNamespace::fresh(),
            &function,
            NativeFunctionRole::Entry,
            None,
        )
        .expect("recompiled declaration");

        assert_ne!(first, second);
        let first_name = module
            .declarations()
            .get_function_decl(first)
            .name
            .as_deref()
            .expect("named first definition");
        let second_name = module
            .declarations()
            .get_function_decl(second)
            .name
            .as_deref()
            .expect("named second definition");
        assert_ne!(first_name, second_name);
        assert!(first_name.ends_with("_e10203040_r00"));
        assert!(second_name.ends_with("_e10203040_r00"));
        assert!(!first_name.contains("quote"));
        assert!(
            first_name
                .bytes()
                .all(|byte| { byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' })
        );
    }

    #[test]
    fn jit_scc_and_fused_roles_are_distinct_inside_one_batch_namespace() {
        let namespace = JitSymbolNamespace::fresh();
        let entry = 17;
        let roles = [
            NativeFunctionRole::Entry,
            NativeFunctionRole::TailBody,
            NativeFunctionRole::TailEntry,
            NativeFunctionRole::FusedCall,
            NativeFunctionRole::FusedBody,
            NativeFunctionRole::FusedEntry,
            NativeFunctionRole::FusedTail,
        ];
        let names: HashSet<_> = roles
            .into_iter()
            .map(|role| namespace.function_name(NativeFunctionIdentity::new(entry, role)))
            .collect();

        assert_eq!(names.len(), roles.len());
    }

    #[test]
    fn fused_body_artifact_identity_is_independent_of_scc_member_order() {
        fn member(entry_label: u32) -> SccMember {
            SccMember {
                func_ir: FunctionIr {
                    name: atom_index("member"),
                    arity: 0,
                    entry: Label(entry_label),
                },
                y_depth: Vec::new(),
                cache_guarded_x_operands: false,
            }
        }

        let requested_head_first = [member(23), member(7), member(41)];
        let different_head_first = [member(41), member(23), member(7)];
        let first_identity = canonical_fused_body_identity(&requested_head_first);
        let second_identity = canonical_fused_body_identity(&different_head_first);

        assert_eq!(first_identity, second_identity);
        assert_eq!(first_identity.entry_label(), 7);
        let artifact = ArtifactKeyDigest::new([0x5a; 32]);
        assert_eq!(
            ArtifactFunctionSymbol::new(artifact, first_identity).linker_name(),
            ArtifactFunctionSymbol::new(artifact, second_identity).linker_name()
        );
    }

    fn static_append_ext() -> dreamvm_ir::ExtFunc {
        let bif_table = BifTable::new();
        let mut ext = dreamvm_ir::ExtFunc::new(atom_index("erlang"), atom_index("++"), 2);
        if let Some(bif_ref) = bif_table.lookup("erlang", "++", 2) {
            ext.set_bif_ref(bif_ref);
        }
        ext
    }

    fn append_nil_window_instrs(extra_after_restore: Vec<Instruction>) -> Vec<Instruction> {
        let mut instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(lit(Term::nil())),
                dst: Register::X(1),
            },
            Instruction::CallExt {
                arity: 2,
                dest: static_append_ext(),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
        ];
        instrs.extend(extra_after_restore);
        instrs.push(Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        });
        instrs
    }

    fn append_nil_frame_window_instrs(tail_label: u32) -> Vec<Instruction> {
        vec![
            Instruction::Label { n: 2 },
            Instruction::Allocate {
                stack_need: 1,
                live: 2,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(lit(Term::nil())),
                dst: Register::X(1),
            },
            Instruction::CallExt {
                arity: 2,
                dest: static_append_ext(),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::CallOnly {
                label: Label(tail_label),
                arity: 2,
            },
        ]
    }

    #[test]
    fn append_nil_rhs_window_is_cacheable_when_source_is_invariant() {
        let instrs = append_nil_window_instrs(Vec::new());
        let window =
            static_append_nil_rhs_window(&instrs, 1).expect("append nil window should match");

        assert_eq!(window.src_x, 1);
        assert!(
            window.cacheable,
            "source X register is only clobbered inside the skipped append window"
        );
    }

    #[test]
    fn append_nil_rhs_window_rejects_cache_when_source_is_written_later() {
        let instrs = append_nil_window_instrs(vec![Instruction::Move {
            src: Operand::Literal(atom_lit("changed")),
            dst: Register::X(1),
        }]);
        let window =
            static_append_nil_rhs_window(&instrs, 1).expect("append nil window should match");

        assert!(
            !window.cacheable,
            "a source write outside the skipped window must keep validation uncached"
        );
    }

    #[test]
    fn append_nil_rhs_frame_window_matches_self_tail_save_restore() {
        let instrs = append_nil_frame_window_instrs(2);
        let window = static_append_nil_rhs_frame_window(&instrs, 1, 2, 2)
            .expect("self-tail append frame window should match");

        assert_eq!(window.append_src_x, 1);
        assert_eq!(window.end, 9);
    }

    #[test]
    fn append_nil_rhs_frame_window_requires_self_tail_backedge() {
        let instrs = append_nil_frame_window_instrs(99);

        assert!(
            static_append_nil_rhs_frame_window(&instrs, 1, 2, 2).is_none(),
            "frame elision is only valid for the self-tail loop backedge"
        );
    }

    #[test]
    fn raw_ext_fixnum_summary_detects_simple_add_leaf() {
        let bif_table = BifTable::new();
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
            },
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Register(Register::X(1)),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "+"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];

        let raw = summarize_ext_raw_fixnum(&instrs, &bif_table)
            .expect("simple add leaf should get a raw ext summary");

        assert!(matches!(raw.op, IntFastOp::Add));
        assert_eq!(raw.a_x, 0);
        assert_eq!(raw.b_x, 1);
        assert_eq!(raw.dst_x, 0);
        assert_eq!(raw.reduction_cost, 3);
    }

    #[test]
    fn raw_ext_fixnum_summary_attaches_to_callext_fixture_add() {
        let atoms = AtomTable::default();
        let bif = Arc::new(BifTable::new());
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
            .expect("parse jit_callext_b");
        let module =
            lower(&repr, &TableLowerer(&atoms), bif.as_ref()).expect("lower jit_callext_b");
        let add = atoms.intern("add").expect("intern add");
        let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");

        let compiled = compiler
            .compile_function(&module, add, 2)
            .expect("compile jit_callext_b:add/2");
        let raw = compiled
            .raw_ext_fixnum
            .expect("jit_callext_b:add/2 should carry a raw ext summary");

        assert!(matches!(raw.op, IntFastOp::Add));
        assert_eq!(raw.a_x, 0);
        assert_eq!(raw.b_x, 1);
        assert_eq!(raw.dst_x, 0);
    }

    #[test]
    fn lattice_eligible_allows_nonfixnum_base_case_exit_write() {
        let bif_table = BifTable::new();
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsLt {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(Term::int(1))),
            },
            Instruction::Move {
                src: Operand::Literal(atom_lit("done")),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(Term::int(1))),
                dst: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "+"),
                a: Operand::Register(Register::X(1)),
                b: Operand::Literal(lit(Term::int(1))),
                dst: Register::X(1),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            lattice_eligible_for(&instrs, 2, 2, &bif_table),
            "an exit-only non-fixnum accumulator write must not poison the \
             recursive backedge"
        );
    }

    #[test]
    fn lattice_eligible_rejects_nonfixnum_accumulator_write_reaching_backedge() {
        let bif_table = BifTable::new();
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsLt {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(Term::int(1))),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::Move {
                src: Operand::Literal(atom_lit("done")),
                dst: Register::X(1),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(Term::int(1))),
                dst: Register::X(0),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            !lattice_eligible_for(&instrs, 2, 2, &bif_table),
            "a non-fixnum accumulator value that can reach the self-tail \
             backedge must keep the lattice inactive"
        );
    }

    #[test]
    fn lattice_eligible_rejects_call_clobbered_accumulator_at_backedge() {
        let bif_table = BifTable::new();
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::Call {
                label: Label(100),
                arity: 1,
            },
            // Rewrite X0 after the call, but leave X1 as whatever the callee
            // may have put in the shared X bank. The backedge must reject the
            // lattice because not every accumulator is known fixnum anymore.
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(Term::int(1))),
                dst: Register::X(0),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            !lattice_eligible_for(&instrs, 2, 2, &bif_table),
            "a native non-tail call must invalidate accumulator facts for the \
             shared X bank unless every accumulator is rewritten before the \
             self-tail backedge"
        );
    }

    /// Two `AtomIndex` values wrapping the same canonical atom but carrying
    /// different packed bits (different table index and generation) must
    /// produce the same `CacheKey` and therefore hit the same cache entry.
    ///
    /// This is the invariant broken by the old `(name.as_packed(), arity)` key:
    /// `as_packed()` returns raw u64 bits that differ across module generations
    /// and table-free `pack(a, 0, 0)` vs. intern-assigned `pack(a, N, G)`.
    /// The fix keys on `AtomIndex` directly; its `Eq`/`Hash` delegate to the
    /// canonical `erly_symbols::Atom` (see `dreamvm_term::AtomIndex`).
    #[test]
    fn cache_key_is_canonical_not_packed() {
        // Construct two AtomIndex values for the same atom name with different
        // packed bits (index=1,gen=0 vs. index=99,gen=15).
        let atom: erly_symbols::Atom = "my_func".parse().expect("valid atom");
        let idx_a = AtomIndex::pack(atom.clone(), 1, 0);
        let idx_b = AtomIndex::pack(atom.clone(), 99, 15);

        // Sanity: packed bits differ, canonical equality holds.
        assert_ne!(
            idx_a.as_packed(),
            idx_b.as_packed(),
            "test requires different packed bits"
        );
        assert_eq!(idx_a, idx_b, "AtomIndex Eq must delegate to canonical atom");

        let m: erly_symbols::Atom = "my_mod".parse().expect("valid atom");
        let m_idx = AtomIndex::pack(m, 1, 0);
        let module = DreamModule::with_defaults(
            m_idx,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );

        let key_a = cache_key(&module, &idx_a, 2);
        let key_b = cache_key(&module, &idx_b, 2);

        assert_eq!(
            key_a, key_b,
            "cache_key must be equal for canonically-equal AtomIndex values \
             regardless of packed bits (index/generation)"
        );

        // Verify HashMap deduplication: inserting under idx_a and looking up
        // under idx_b must find the same entry.
        let mut map: HashMap<CacheKey, &'static str> = HashMap::new();
        map.insert(cache_key(&module, &idx_a, 2), "compiled");
        assert_eq!(
            map.get(&cache_key(&module, &idx_b, 2)).copied(),
            Some("compiled"),
            "lookup under different-packed-bits AtomIndex must hit the same entry"
        );

        // Different arity still misses.
        assert!(
            !map.contains_key(&cache_key(&module, &idx_b, 3)),
            "different arity must not collide"
        );
    }

    /// The same `{function, arity}` in two different modules must produce
    /// distinct cache keys: a compiled body or interpreter-only mark from one
    /// module must never satisfy a lookup for a different module.
    #[test]
    fn cache_key_distinguishes_modules() {
        let func: erly_symbols::Atom = "foo".parse().expect("valid");
        let func_idx = AtomIndex::pack(func, 1, 0);

        let mod_a: erly_symbols::Atom = "mod_a".parse().expect("valid");
        let mod_b: erly_symbols::Atom = "mod_b".parse().expect("valid");
        let mod_a_idx = AtomIndex::pack(mod_a, 1, 0);
        let mod_b_idx = AtomIndex::pack(mod_b, 1, 0);
        let module_a = DreamModule::with_defaults(
            mod_a_idx,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let module_b = DreamModule::with_defaults(
            mod_b_idx,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );

        assert_ne!(
            cache_key(&module_a, &func_idx, 1),
            cache_key(&module_b, &func_idx, 1),
            "same function/arity in different modules must not collide"
        );
    }

    /// Different atom names must not share a cache entry even if their packed
    /// representations happen to collide (index and generation are the same).
    #[test]
    fn cache_key_distinguishes_different_atoms() {
        let foo: erly_symbols::Atom = "foo".parse().expect("valid");
        let bar: erly_symbols::Atom = "bar".parse().expect("valid");
        // Give them the same index+generation to ensure only the atom name
        // drives separation.
        let idx_foo = AtomIndex::pack(foo, 1, 0);
        let idx_bar = AtomIndex::pack(bar, 1, 0);

        let m: erly_symbols::Atom = "m".parse().expect("valid");
        let m_idx = AtomIndex::pack(m, 1, 0);
        let module = DreamModule::with_defaults(
            m_idx,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );

        assert_ne!(
            cache_key(&module, &idx_foo, 1),
            cache_key(&module, &idx_bar, 1),
            "different atoms must produce different cache keys"
        );
    }

    #[test]
    fn cache_key_distinguishes_synthetic_generations_but_preserves_clones() {
        let module_name = atom_index("synthetic_generation_target");
        let function = atom_index("version");
        let first = DreamModule::with_defaults(
            module_name.clone(),
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let first_clone = first.clone();
        let second = DreamModule::with_defaults(
            module_name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );

        assert_eq!(
            cache_key(&first, &function, 0),
            cache_key(&first_clone, &function, 0)
        );
        assert_ne!(
            cache_key(&first, &function, 0),
            cache_key(&second, &function, 0)
        );
    }

    #[test]
    fn raw_beam_cache_identity_is_exact_and_same_bytes_are_reusable() {
        let atoms = AtomTable::default();
        let bif = BifTable::new();
        let lower_fixture = |name| {
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                .unwrap_or_else(|error| panic!("parse {name}: {error}"));
            lower(&repr, &TableLowerer(&atoms), &bif)
                .unwrap_or_else(|error| panic!("lower {name}: {error}"))
        };

        let first = lower_fixture("delete_reload_target");
        let same_bytes = lower_fixture("delete_reload_target");
        let changed = lower_fixture("delete_reload_target_v2");
        let version = atoms.intern("version").expect("intern version");

        assert_eq!(
            cache_key(&first, &version, 0),
            cache_key(&same_bytes, &version, 0),
            "independent module objects lowered from identical complete raw bytes may share code",
        );
        assert_ne!(
            cache_key(&first, &version, 0),
            cache_key(&changed, &version, 0),
            "different complete raw BEAM inputs must not share native code",
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn static_publication_accepts_only_the_exact_current_raw_generation() {
        let atoms = AtomTable::default();
        let bif = BifTable::new();
        let lower_fixture = |name| {
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                .unwrap_or_else(|error| panic!("parse {name}: {error}"));
            lower(&repr, &TableLowerer(&atoms), &bif)
                .unwrap_or_else(|error| panic!("lower {name}: {error}"))
        };
        let retained = lower_fixture("delete_reload_target");
        let same_generation = lower_fixture("delete_reload_target");
        let replacement = lower_fixture("delete_reload_target_v2");

        assert!(
            static_module_matches_current(&retained, Some(&same_generation)),
            "independent lowering of the exact committed bytes remains admissible"
        );
        assert!(
            !static_module_matches_current(&retained, Some(&replacement)),
            "an old artifact must not publish after a replacement commits"
        );
        assert!(
            !static_module_matches_current(&retained, None),
            "a staged first-load candidate has no committed current generation"
        );
        assert!(
            !static_module_is_current(&retained, None),
            "standalone calls cannot substitute for code-server commitment"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    fn retained_test_hook(
        bif_table: &Arc<BifTable>,
        registration: &'static dreamvm_native_code::StaticArtifactRegistration,
    ) -> CraneliftLeafJit {
        let static_catalog = StaticArtifactCatalog::reconcile(Box::leak(Box::new([registration])))
            .expect("retained test catalog");
        CraneliftLeafJit {
            cache: std::cell::RefCell::new(JitCache::new()),
            compiler: std::cell::RefCell::new(
                JitCompiler::new(Arc::clone(bif_table)).expect("test JIT compiler"),
            ),
            static_catalog,
            static_entries: std::cell::RefCell::new(HashMap::new()),
            static_fallbacks: std::cell::RefCell::new(HashMap::new()),
            call_counts: std::cell::RefCell::new(HashMap::new()),
            deopt_counts: std::cell::RefCell::new(HashMap::new()),
            epoch: std::cell::RefCell::new(None),
        }
    }

    #[cfg(feature = "unsafe-jit")]
    fn retained_bytecode_outcome(
        module: &DreamModule,
        function: &AtomIndex,
        arity: u32,
        args: &[Term],
        bif_table: &BifTable,
        budget: i32,
    ) -> (Result<Term, dreamvm_interp::InterpError>, i32) {
        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("node atom");
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
        let mut process = dreamvm_interp::Process::new(pid);
        process.set_args(args);
        process.ip = module
            .resolve_function(function, arity)
            .expect("fixture entry resolves");
        process.fcalls = budget;
        let outcome = dreamvm_interp::Dispatcher::new(&mut process, module, bif_table, None)
            .with_preemptible(true)
            .run();
        (outcome, budget - process.fcalls)
    }

    #[cfg(feature = "unsafe-jit")]
    fn retained_bytecode_execution(
        module: &DreamModule,
        function: &AtomIndex,
        arity: u32,
        args: &[Term],
        bif_table: &BifTable,
        budget: i32,
    ) -> (Term, i32) {
        let (outcome, reductions) =
            retained_bytecode_outcome(module, function, arity, args, bif_table, budget);
        (
            outcome.expect("fixture bytecode completes in one slot"),
            reductions,
        )
    }

    #[cfg(feature = "unsafe-jit")]
    fn reconstruct_retained_unwind(
        process: &mut dreamvm_interp::Process,
        frames: Vec<dreamvm_interp::UnwoundFrame>,
    ) {
        let frame_count = frames.len();
        for (index, activation) in frames.into_iter().rev().enumerate() {
            let y_len = activation.y_frame.len();
            let y_base = process.y_top;
            let y_top = y_base + y_len;
            if process.y_stack.len() < y_top {
                process.y_stack.resize(y_top, Term::nil());
            }
            for (offset, value) in activation.y_frame.into_iter().enumerate() {
                process.y_stack[y_base + offset] = value;
            }
            process.y_top = y_top;
            process.stack_words = process.stack_words.saturating_add(y_len.saturating_add(1));

            if index + 1 == frame_count {
                process.ip = activation.resume_ip;
            } else {
                process.call_stack.push(dreamvm_interp::ReturnFrame {
                    return_ip: activation.resume_ip,
                    return_module: None,
                    caller_y_top: process.y_top,
                    caller_stack_words: process.stack_words,
                    return_trace: None,
                });
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    fn resume_retained_unwind(
        process: &mut dreamvm_interp::Process,
        frames: Vec<dreamvm_interp::UnwoundFrame>,
        module: &DreamModule,
        bif_table: &BifTable,
    ) -> Result<Term, dreamvm_interp::InterpError> {
        reconstruct_retained_unwind(process, frames);
        dreamvm_interp::Dispatcher::new(process, module, bif_table, None)
            .with_preemptible(true)
            .run()
    }

    #[cfg(feature = "unsafe-jit")]
    fn run_bytecode_slots(
        process: &mut dreamvm_interp::Process,
        module: &DreamModule,
        bif_table: &BifTable,
        slot_budget: i32,
        mut reductions: i32,
    ) -> (Result<Term, dreamvm_interp::InterpError>, i32, usize) {
        let mut yields = 0;
        loop {
            let before = process.fcalls;
            let outcome = dreamvm_interp::Dispatcher::new(process, module, bif_table, None)
                .with_preemptible(true)
                .run();
            reductions += before - process.fcalls;
            match outcome {
                Err(dreamvm_interp::InterpError::Yielded { resume_ip }) => {
                    yields += 1;
                    process.ip = resume_ip;
                    process.fcalls = slot_budget;
                }
                outcome => return (outcome, reductions, yields),
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    struct RetainedAccountingFixture {
        // Drop the registered binding before its compiler releases executable
        // memory.
        compiled: CompiledFunction,
        _compiler: JitCompiler,
        module: Arc<DreamModule>,
        registration: &'static dreamvm_native_code::StaticArtifactRegistration,
        function: AtomIndex,
        arity: u32,
        entry: NativeEntry,
        bif_abi: Fingerprint,
    }

    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    fn retained_accounting_fixture(bif_table: &Arc<BifTable>) -> RetainedAccountingFixture {
        retained_execution_fixture(bif_table, "trace_events", "add", 2)
    }

    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    fn retained_execution_fixture(
        bif_table: &Arc<BifTable>,
        fixture_name: &str,
        function_name: &str,
        arity: u32,
    ) -> RetainedAccountingFixture {
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)
            .expect("dense test BIF table");
        let atoms = AtomTable::default();
        let source_module = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture_name))
                .unwrap_or_else(|error| panic!("{fixture_name} fixture parses: {error}")),
            &TableLowerer(&atoms),
            bif_table.as_ref(),
        )
        .unwrap_or_else(|error| panic!("{fixture_name} fixture lowers: {error}"));
        let source_function = source_module
            .functions
            .iter()
            .find(|function| {
                function.name.atom().as_str() == function_name && function.arity == arity
            })
            .unwrap_or_else(|| panic!("{fixture_name} contains {function_name}/{arity}"));
        let mut compiler = JitCompiler::new(Arc::clone(bif_table)).expect("test JIT compiler");
        let compiled = compiler
            .compile_function(
                &source_module,
                source_function.name.clone(),
                source_function.arity,
            )
            .unwrap_or_else(|error| {
                panic!("{fixture_name}:{function_name}/{arity} compiles: {error}")
            });
        // SAFETY: `compiled.code_ptr` is a finalized `main_sig` function with
        // exactly the persistent `NativeEntry` ABI, as enforced by
        // `JitCompiler::compile_function`.
        let entry: NativeEntry = unsafe { std::mem::transmute(compiled.code_ptr) };
        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact_with_entry(
                bif_abi,
                fixture_name,
                function_name,
                arity,
                entry,
            );
        assert_eq!(
            module.metadata.source_identity, source_module.metadata.source_identity,
            "retained text and bytecode must name the same complete raw BEAM"
        );

        RetainedAccountingFixture {
            compiled,
            _compiler: compiler,
            module: Arc::new(module),
            registration,
            function,
            arity,
            entry,
            bif_abi,
        }
    }

    #[cfg(feature = "unsafe-jit")]
    struct RetainedRecursiveAccountingFixture {
        // Drop the registered bindings before their compiler releases
        // executable memory.
        _compiled: CompiledFunction,
        _compiler: JitCompiler,
        module: Arc<DreamModule>,
        registration: &'static dreamvm_native_code::StaticArtifactRegistration,
        function: AtomIndex,
        arity: u32,
        entries: HashMap<u32, NativeEntry>,
        role: NativeFunctionRole,
        bif_abi: Fingerprint,
    }

    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    fn retained_recursive_accounting_fixture(
        bif_table: &Arc<BifTable>,
        function_name: &str,
        arity: u32,
    ) -> RetainedRecursiveAccountingFixture {
        fn collect_entries(
            module: &DreamModule,
            compiled: &CompiledFunction,
            entries: &mut HashMap<u32, NativeEntry>,
        ) {
            let function = module
                .functions
                .iter()
                .find(|function| function.name == compiled.name && function.arity == compiled.arity)
                .expect("compiled SCC member belongs to its source module");
            // SAFETY: every compiled pointer is a finalized `main_sig` entry
            // with the persistent `NativeEntry` ABI.
            let entry: NativeEntry =
                unsafe { std::mem::transmute::<*const u8, NativeEntry>(compiled.code_ptr) };
            assert!(
                entries.insert(function.entry.0, entry).is_none(),
                "one compiled entry exists per SCC member"
            );
            for callee in &compiled._native_callees {
                collect_entries(module, callee, entries);
            }
        }

        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)
            .expect("dense test BIF table");
        let atoms = AtomTable::default();
        let source_module = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes("rec_mutual"))
                .expect("rec_mutual fixture parses"),
            &TableLowerer(&atoms),
            bif_table.as_ref(),
        )
        .expect("rec_mutual fixture lowers");
        let source_function = source_module
            .functions
            .iter()
            .find(|function| {
                function.name.atom().as_str() == function_name && function.arity == arity
            })
            .unwrap_or_else(|| panic!("rec_mutual contains {function_name}/{arity}"));
        let mut compiler = JitCompiler::new(Arc::clone(bif_table)).expect("test JIT compiler");
        let compiled = compiler
            .compile_function(
                &source_module,
                source_function.name.clone(),
                source_function.arity,
            )
            .unwrap_or_else(|error| panic!("rec_mutual:{function_name}/{arity} compiles: {error}"));
        assert!(compiled.recursive, "fixture entry compiles as an SCC");
        let mut entries = HashMap::new();
        collect_entries(&source_module, &compiled, &mut entries);
        assert_eq!(
            entries.len(),
            compiled.scc_group.len(),
            "every retained SCC member has a real finalized wrapper"
        );

        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact_with_entries(
                bif_abi,
                "rec_mutual",
                function_name,
                arity,
                |identity| entries.get(&identity.entry_label()).copied(),
            );
        assert_eq!(
            module.metadata.source_identity, source_module.metadata.source_identity,
            "retained text and bytecode must name the same complete raw BEAM"
        );
        for (&entry_label, &entry) in &entries {
            let retained = registration
                .entries()
                .iter()
                .find(|descriptor| descriptor.definition().entry_label() == entry_label)
                .expect("every compiled SCC member has a retained descriptor");
            assert_eq!(
                retained.entry() as usize,
                entry as usize,
                "each SCC descriptor must retain its real finalized wrapper"
            );
        }
        let entry_label = module
            .functions
            .iter()
            .find(|candidate| candidate.name == function && candidate.arity == arity)
            .expect("retained function resolves")
            .entry
            .0;
        let role = registration
            .entries()
            .iter()
            .find(|descriptor| descriptor.definition().entry_label() == entry_label)
            .expect("retained function has a catalog descriptor")
            .definition()
            .role();

        RetainedRecursiveAccountingFixture {
            _compiled: compiled,
            _compiler: compiler,
            module: Arc::new(module),
            registration,
            function,
            arity,
            entries,
            role,
            bif_abi,
        }
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_execution_and_typed_fallback_charge_equivalent_reductions() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_accounting_fixture(&bif_table);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let retained_hook = retained_test_hook(&bif_table, fixture.registration);
        retained_hook.sync_epoch(&epoch);
        assert_eq!(
            retained_hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        let retained_key = cache_key(fixture.module.as_ref(), &fixture.function, fixture.arity);
        let retained_context = retained_hook
            .static_entries
            .borrow()
            .get(&retained_key)
            .expect("retained add/2 is published")
            .code_ctx();
        assert_ne!(
            retained_context,
            fixture.compiled.entry_handle().code_ctx,
            "retained execution must use the catalog-rebuilt code context"
        );

        let args = [Term::int(17), Term::int(25)];
        let mut retained_regs = args.to_vec();
        let mut retained_fcalls = BUDGET;
        let retained_result = match dreamvm_interp::LeafJitHook::try_call(
            &retained_hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut retained_regs,
            &bif_table,
            &mut retained_fcalls,
            false,
            Some(&fixture.module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(result)) => result,
            _ => panic!("retained add/2 must complete natively"),
        };
        let retained_reductions = BUDGET - retained_fcalls;
        assert!(
            retained_reductions > 0,
            "retained execution must consume scheduler reductions"
        );

        let stale_bif_abi = Fingerprint::new([0xa5; 32]);
        assert_ne!(stale_bif_abi, fixture.bif_abi);
        let (fallback_module, fallback_registration, fallback_function, fallback_arity) =
            crate::static_catalog::tests::fixture_artifact_with_entry(
                stale_bif_abi,
                "trace_events",
                "add",
                2,
                fixture.entry,
            );
        assert_eq!(
            fallback_module.metadata.source_identity, fixture.module.metadata.source_identity,
            "typed rejection must preserve the exact raw-BEAM generation"
        );
        let fallback_hook = retained_test_hook(&bif_table, fallback_registration);
        fallback_hook.sync_epoch(&epoch);
        let fallback = match fallback_hook.install_static_entry(
            &fallback_module,
            Some(&fallback_module),
            &fallback_function,
            fallback_arity,
            &bif_table,
            &epoch,
        ) {
            StaticEntryInstall::NonNative(reason @ StaticEntryFallback::BifInventory { .. }) => {
                reason
            }
            _ => panic!("BIF-incompatible retained artifact must be typed fallback"),
        };
        fallback_hook.record_static_fallback(
            &fallback_module,
            &fallback_function,
            fallback_arity,
            fallback,
        );
        let mut fallback_regs = args.to_vec();
        let mut fallback_fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &fallback_hook,
                &fallback_module,
                &fallback_function,
                fallback_arity,
                &mut fallback_regs,
                &bif_table,
                &mut fallback_fcalls,
                false,
                None,
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert_eq!(
            fallback_fcalls, BUDGET,
            "typed admission rejection must leave bytecode's budget untouched"
        );

        let (bytecode_result, bytecode_reductions) = retained_bytecode_execution(
            &fallback_module,
            &fallback_function,
            fallback_arity,
            &args,
            &bif_table,
            BUDGET,
        );
        assert_eq!(retained_result, Term::int(42));
        assert_eq!(retained_result, bytecode_result);
        assert_eq!(
            retained_reductions, bytecode_reductions,
            "retained native completion and typed bytecode fallback must charge \
             the same executed path"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_map_assoc_executes_through_rebuilt_helper_context() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_execution_fixture(&bif_table, "map_ops_test", "assoc_guarded", 3);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, fixture.registration);
        hook.sync_epoch(&epoch);
        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        assert!(
            hook.cache.borrow().compiled.is_empty(),
            "retained map execution must not populate the dynamic cache"
        );
        let retained_key = cache_key(fixture.module.as_ref(), &fixture.function, fixture.arity);
        let retained_context = hook
            .static_entries
            .borrow()
            .get(&retained_key)
            .expect("retained assoc_guarded/3 is published")
            .code_ctx();
        assert_ne!(
            retained_context,
            fixture.compiled.entry_handle().code_ctx,
            "the retained map helper must use the catalog-rebuilt context"
        );

        let seed = Term::atom("seed".parse().expect("seed atom"));
        let answer = Term::atom("answer".parse().expect("answer atom"));
        let original = Term::map_from_pairs(vec![(seed.clone(), Term::int(1))]);
        let args = [original.clone(), answer.clone(), Term::int(42)];
        let expected = Term::map_from_pairs(vec![(seed, Term::int(1)), (answer, Term::int(42))]);
        let mut retained_regs = args.to_vec();
        let mut retained_fcalls = BUDGET;
        let retained_result = match dreamvm_interp::LeafJitHook::try_call(
            &hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut retained_regs,
            &bif_table,
            &mut retained_fcalls,
            false,
            Some(&fixture.module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(result)) => result,
            _ => panic!("retained assoc_guarded/3 must complete natively"),
        };
        let retained_reductions = BUDGET - retained_fcalls;
        let (bytecode_result, bytecode_reductions) = retained_bytecode_execution(
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &args,
            &bif_table,
            BUDGET,
        );

        assert_eq!(original, args[0], "native map association is persistent");
        assert_eq!(retained_result, expected);
        assert_eq!(retained_result, bytecode_result);
        assert_eq!(
            retained_reductions, bytecode_reductions,
            "retained helper dispatch and typed bytecode must charge the same path"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_mixed_catalog_rejects_receive_without_poisoning_native_sibling() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_accounting_fixture(&bif_table);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, fixture.registration);
        hook.sync_epoch(&epoch);
        let receive = fixture
            .module
            .functions
            .iter()
            .find(|function| function.name.atom().as_str() == "recv_one" && function.arity == 0)
            .expect("trace_events contains recv_one/0");

        let fallback = match hook.install_static_entry(
            fixture.module.as_ref(),
            Some(fixture.module.as_ref()),
            &receive.name,
            receive.arity,
            &bif_table,
            &epoch,
        ) {
            StaticEntryInstall::NonNative(reason @ StaticEntryFallback::NoCatalogEntry) => reason,
            outcome => panic!("retained recv_one/0 must be typed fallback: {outcome:?}"),
        };
        hook.record_static_fallback(
            fixture.module.as_ref(),
            &receive.name,
            receive.arity,
            fallback,
        );
        assert!(hook.static_entries.borrow().is_empty());

        let mut receive_regs = Vec::new();
        let mut receive_fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &hook,
                fixture.module.as_ref(),
                &receive.name,
                receive.arity,
                &mut receive_regs,
                &bif_table,
                &mut receive_fcalls,
                false,
                Some(&fixture.module),
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert!(receive_regs.is_empty());
        assert_eq!(
            receive_fcalls, BUDGET,
            "receive fallback must leave bytecode's budget untouched"
        );

        let (receive_result, receive_reductions) = retained_bytecode_execution(
            fixture.module.as_ref(),
            &receive.name,
            receive.arity,
            &[],
            &bif_table,
            BUDGET,
        );
        assert_eq!(
            receive_result,
            Term::atom("no_message".parse().expect("atom"))
        );
        assert!(receive_reductions > 0);

        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
            "a rejected receive must not poison its retained sibling"
        );
        let mut add_regs = vec![Term::int(17), Term::int(25)];
        let mut add_fcalls = BUDGET;
        match dreamvm_interp::LeafJitHook::try_call(
            &hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut add_regs,
            &bif_table,
            &mut add_fcalls,
            false,
            Some(&fixture.module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(result)) => assert_eq!(result, Term::int(42)),
            _ => panic!("retained add/2 sibling must run natively"),
        }
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_fun_badarity_fallback_preserves_budget_and_exact_bytecode() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (module, registration) =
            crate::static_catalog::tests::fixture_artifact_registration(bif_abi, "fun_call_test");
        assert!(
            !registration.entries().is_empty(),
            "the real artifact must retain native siblings"
        );
        let (function, arity, entry_label) = module
            .functions
            .iter()
            .find(|function| {
                function.name.atom().as_str() == "apply_badarity" && function.arity == 0
            })
            .map(|function| (function.name.clone(), function.arity, function.entry.0))
            .expect("fun_call_test contains apply_badarity/0");
        assert!(
            registration
                .entries()
                .iter()
                .all(|entry| entry.definition().entry_label() != entry_label),
            "fun construction must remain absent from the retained catalog"
        );

        let module = Arc::new(module);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, registration);
        hook.sync_epoch(&epoch);
        let fallback = match hook.install_static_entry(
            module.as_ref(),
            Some(module.as_ref()),
            &function,
            arity,
            &bif_table,
            &epoch,
        ) {
            StaticEntryInstall::NonNative(reason @ StaticEntryFallback::NoCatalogEntry) => reason,
            outcome => panic!("retained apply_badarity/0 must be typed fallback: {outcome:?}"),
        };
        hook.record_static_fallback(module.as_ref(), &function, arity, fallback);
        assert!(hook.static_entries.borrow().is_empty());

        let mut regs = Vec::new();
        let mut fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &hook,
                module.as_ref(),
                &function,
                arity,
                &mut regs,
                &bif_table,
                &mut fcalls,
                false,
                Some(&module),
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert!(regs.is_empty());
        assert_eq!(
            fcalls, BUDGET,
            "fun fallback must leave bytecode's budget untouched"
        );

        let (result, reductions) =
            retained_bytecode_execution(module.as_ref(), &function, arity, &[], &bif_table, BUDGET);
        assert_eq!(result, Term::atom("badarity_caught".parse().expect("atom")));
        assert!(reductions > 0);
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_process_calls_precede_dynamic_process_compilation() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let retained = retained_accounting_fixture(&bif_table);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let retained_hook = retained_test_hook(&bif_table, retained.registration);
        retained_hook.sync_epoch(&epoch);
        let mut retained_regs = vec![Term::int(19), Term::int(23)];
        let mut retained_fcalls = BUDGET;
        match retained_hook.try_retained_process_call(
            retained.module.as_ref(),
            Some(retained.module.as_ref()),
            &retained.function,
            retained.arity,
            &mut retained_regs,
            &bif_table,
            &mut retained_fcalls,
            false,
            Some(&retained.module),
            &epoch,
            None,
        ) {
            Some(LeafJitOutcome::Ran(Ok(result))) => assert_eq!(result, Term::int(42)),
            _ => panic!("the process seam must select retained add/2"),
        }
        assert!(
            retained_hook.cache.borrow().compiled.is_empty(),
            "retained process execution must not compile dynamic code"
        );

        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (fallback_module, fallback_registration) =
            crate::static_catalog::tests::fixture_artifact_registration(bif_abi, "fun_call_test");
        let fallback_module = Arc::new(fallback_module);
        let fallback_function = fallback_module
            .functions
            .iter()
            .find(|function| {
                function.name.atom().as_str() == "apply_badarity" && function.arity == 0
            })
            .expect("fun_call_test contains apply_badarity/0");
        let fallback_hook = retained_test_hook(&bif_table, fallback_registration);
        fallback_hook.sync_epoch(&epoch);
        let mut fallback_regs = Vec::new();
        let mut fallback_fcalls = BUDGET;
        assert!(matches!(
            fallback_hook.try_retained_process_call(
                fallback_module.as_ref(),
                Some(fallback_module.as_ref()),
                &fallback_function.name,
                fallback_function.arity,
                &mut fallback_regs,
                &bif_table,
                &mut fallback_fcalls,
                false,
                Some(&fallback_module),
                &epoch,
                None,
            ),
            Some(LeafJitOutcome::InterpreterOnly)
        ));
        assert_eq!(fallback_fcalls, BUDGET);
        assert!(fallback_hook.static_entries.borrow().is_empty());
        assert!(fallback_hook.cache.borrow().compiled.is_empty());
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_process_calls_reject_staged_and_replaced_generations() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let retained = retained_accounting_fixture(&bif_table);
        let replacement_source = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "delete_reload_target_v2",
            ))
            .expect("replacement fixture parses"),
            &TableLowerer(&AtomTable::default()),
            bif_table.as_ref(),
        )
        .expect("replacement fixture lowers");
        let mut replacement = retained.module.as_ref().clone();
        replacement.metadata.source_identity = replacement_source.metadata.source_identity;
        let dreamvm_ir::BeamSourceIdentity::RawBeam(artifact_generation) =
            retained.module.metadata.source_identity
        else {
            panic!("retained fixture must preserve raw BEAM identity");
        };
        let dreamvm_ir::BeamSourceIdentity::RawBeam(replacement_generation) =
            replacement.metadata.source_identity
        else {
            panic!("replacement fixture must preserve raw BEAM identity");
        };
        assert_ne!(artifact_generation, replacement_generation);

        for (boundary, current, expected_current) in [
            ("staged", None, None),
            ("replaced", Some(&replacement), Some(replacement_generation)),
        ] {
            let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
            let hook = retained_test_hook(&bif_table, retained.registration);
            hook.sync_epoch(&epoch);
            let mut regs = vec![Term::int(19), Term::int(23)];
            let mut fcalls = BUDGET;
            assert!(
                matches!(
                    hook.try_retained_process_call(
                        retained.module.as_ref(),
                        current,
                        &retained.function,
                        retained.arity,
                        &mut regs,
                        &bif_table,
                        &mut fcalls,
                        false,
                        Some(&retained.module),
                        &epoch,
                        None,
                    ),
                    Some(LeafJitOutcome::InterpreterOnly)
                ),
                "{boundary} retained process calls must stay typed fallback"
            );
            let key = cache_key(retained.module.as_ref(), &retained.function, retained.arity);
            assert!(matches!(
                hook.static_fallbacks.borrow().get(&key),
                Some(StaticEntryFallback::Generation { artifact, current })
                    if *artifact == artifact_generation && *current == expected_current
            ));
            assert_eq!(fcalls, BUDGET);
            assert!(hook.static_entries.borrow().is_empty());
            assert!(hook.cache.borrow().compiled.is_empty());
        }

        let (result, reductions) = retained_bytecode_execution(
            retained.module.as_ref(),
            &retained.function,
            retained.arity,
            &[Term::int(19), Term::int(23)],
            &bif_table,
            BUDGET,
        );
        assert_eq!(result, Term::int(42));
        assert!(reductions > 0);
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_process_call_retries_after_publication_epoch_race() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let retained = retained_accounting_fixture(&bif_table);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, retained.registration);
        hook.sync_epoch(&epoch);

        epoch.bump();
        let mut raced_regs = vec![Term::int(19), Term::int(23)];
        let mut raced_fcalls = BUDGET;
        assert!(matches!(
            hook.try_retained_process_call(
                retained.module.as_ref(),
                Some(retained.module.as_ref()),
                &retained.function,
                retained.arity,
                &mut raced_regs,
                &bif_table,
                &mut raced_fcalls,
                false,
                Some(&retained.module),
                &epoch,
                None,
            ),
            Some(LeafJitOutcome::NotCompiled)
        ));
        assert_eq!(raced_fcalls, BUDGET);
        assert!(hook.static_entries.borrow().is_empty());
        assert!(hook.static_fallbacks.borrow().is_empty());
        assert!(hook.cache.borrow().compiled.is_empty());

        let mut retry_regs = vec![Term::int(19), Term::int(23)];
        let mut retry_fcalls = BUDGET;
        match hook.try_retained_process_call(
            retained.module.as_ref(),
            Some(retained.module.as_ref()),
            &retained.function,
            retained.arity,
            &mut retry_regs,
            &bif_table,
            &mut retry_fcalls,
            false,
            Some(&retained.module),
            &epoch,
            None,
        ) {
            Some(LeafJitOutcome::Ran(Ok(result))) => assert_eq!(result, Term::int(42)),
            _ => panic!("the exact-current retry must execute retained add/2"),
        }
        assert!(!hook.static_entries.borrow().is_empty());
        assert!(hook.cache.borrow().compiled.is_empty());
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_publication_rebinds_across_equal_generation_vm_epochs() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let retained = retained_accounting_fixture(&bif_table);
        let first_epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let second_epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        assert_eq!(first_epoch.load(), second_epoch.load());
        assert!(!Arc::ptr_eq(&first_epoch, &second_epoch));

        let hook = retained_test_hook(&bif_table, retained.registration);
        hook.sync_epoch(&first_epoch);
        let mut first_regs = vec![Term::int(19), Term::int(23)];
        let mut first_fcalls = BUDGET;
        match hook.try_retained_process_call(
            retained.module.as_ref(),
            Some(retained.module.as_ref()),
            &retained.function,
            retained.arity,
            &mut first_regs,
            &bif_table,
            &mut first_fcalls,
            false,
            Some(&retained.module),
            &first_epoch,
            None,
        ) {
            Some(LeafJitOutcome::Ran(Ok(result))) => assert_eq!(result, Term::int(42)),
            _ => panic!("the first VM must execute retained add/2"),
        }

        let key = cache_key(retained.module.as_ref(), &retained.function, retained.arity);
        let first_target = hook
            .static_entries
            .borrow()
            .get(&key)
            .expect("the first VM publishes retained add/2")
            .target();
        let first_code_ctx = first_target.target.code_ctx;
        assert!(
            Arc::strong_count(&first_target) > 1,
            "the hook and dispatch slot must retain the first VM target"
        );

        hook.sync_epoch(&second_epoch);
        assert!(hook.static_entries.borrow().is_empty());
        assert!(hook.static_fallbacks.borrow().is_empty());
        assert!(hook.cache.borrow().compiled.is_empty());
        assert_eq!(
            Arc::strong_count(&first_target),
            1,
            "VM handoff must release the old retained and dispatch publications"
        );
        let epoch_state = hook.epoch.borrow();
        let (owner, generation) = epoch_state.as_ref().expect("second VM epoch is recorded");
        assert!(Arc::ptr_eq(owner, &second_epoch));
        assert_eq!(*generation, second_epoch.load());
        drop(epoch_state);

        let mut second_regs = vec![Term::int(19), Term::int(23)];
        let mut second_fcalls = BUDGET;
        match hook.try_retained_process_call(
            retained.module.as_ref(),
            Some(retained.module.as_ref()),
            &retained.function,
            retained.arity,
            &mut second_regs,
            &bif_table,
            &mut second_fcalls,
            false,
            Some(&retained.module),
            &second_epoch,
            None,
        ) {
            Some(LeafJitOutcome::Ran(Ok(result))) => assert_eq!(result, Term::int(42)),
            _ => panic!("the second VM must rebuild and execute retained add/2"),
        }
        let second_target = hook
            .static_entries
            .borrow()
            .get(&key)
            .expect("the second VM publishes retained add/2")
            .target();
        assert!(!Arc::ptr_eq(&first_target, &second_target));
        assert_ne!(
            first_code_ctx, second_target.target.code_ctx,
            "distinct VMs must not share a generation-local code context"
        );
        assert!(hook.cache.borrow().compiled.is_empty());
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_process_epoch_retry(
        function_name: &str,
        arity: u32,
        args: &[Term],
    ) {
        const BUDGET: i32 = 100_000_000;

        let bif_table = Arc::new(BifTable::new());
        let retained = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(retained.role, NativeFunctionRole::FusedEntry);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, retained.registration);
        hook.sync_epoch(&epoch);

        epoch.bump();
        let mut raced_regs = args.to_vec();
        let mut raced_fcalls = BUDGET;
        assert!(matches!(
            hook.try_retained_process_call(
                retained.module.as_ref(),
                Some(retained.module.as_ref()),
                &retained.function,
                retained.arity,
                &mut raced_regs,
                &bif_table,
                &mut raced_fcalls,
                false,
                Some(&retained.module),
                &epoch,
                None,
            ),
            Some(LeafJitOutcome::NotCompiled)
        ));
        assert_eq!(raced_regs, args);
        assert_eq!(raced_fcalls, BUDGET);
        assert!(hook.static_entries.borrow().is_empty());
        assert!(hook.static_fallbacks.borrow().is_empty());
        assert!(hook.cache.borrow().compiled.is_empty());

        let (bytecode_result, _) = retained_bytecode_execution(
            retained.module.as_ref(),
            &retained.function,
            retained.arity,
            args,
            &bif_table,
            BUDGET,
        );
        let mut retry_regs = args.to_vec();
        let mut retry_fcalls = BUDGET;
        match hook.try_retained_process_call(
            retained.module.as_ref(),
            Some(retained.module.as_ref()),
            &retained.function,
            retained.arity,
            &mut retry_regs,
            &bif_table,
            &mut retry_fcalls,
            false,
            Some(&retained.module),
            &epoch,
            None,
        ) {
            Some(LeafJitOutcome::Ran(Ok(result))) => assert_eq!(result, bytecode_result),
            _ => panic!("the exact-current retry must execute retained {function_name}/{arity}"),
        }
        assert!(
            hook.static_entries.borrow().len() > 1,
            "the retry must publish the complete recursive group"
        );
        assert!(retry_fcalls < BUDGET);
        assert!(hook.cache.borrow().compiled.is_empty());
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_process_calls_retry_complete_groups_after_epoch_race() {
        assert_retained_recursive_process_epoch_retry("ta", 1, &[Term::int(24)]);
        let held = Term::tuple(vec![Term::int(11), Term::int(31)]);
        assert_retained_recursive_process_epoch_retry("hev", 2, &[Term::int(9), held]);
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_reductions(
        function_name: &str,
        arity: u32,
        args: &[Term],
        expected_role: NativeFunctionRole,
    ) {
        const BUDGET: i32 = 100_000_000;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(
            fixture.role, expected_role,
            "the real artifact must exercise the intended catalog role"
        );
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let retained_hook = retained_test_hook(&bif_table, fixture.registration);
        retained_hook.sync_epoch(&epoch);
        assert_eq!(
            retained_hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );

        let mut retained_regs = args.to_vec();
        let mut retained_fcalls = BUDGET;
        let retained_result = match dreamvm_interp::LeafJitHook::try_call(
            &retained_hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut retained_regs,
            &bif_table,
            &mut retained_fcalls,
            false,
            Some(&fixture.module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(result)) => result,
            _ => panic!("retained {function_name}/{arity} must run natively"),
        };
        let retained_reductions = BUDGET - retained_fcalls;
        assert!(
            retained_reductions > 0,
            "retained recursion must consume scheduler reductions"
        );

        let stale_bif_abi = Fingerprint::new([0xa5; 32]);
        assert_ne!(stale_bif_abi, fixture.bif_abi);
        let (fallback_module, fallback_registration, fallback_function, fallback_arity) =
            crate::static_catalog::tests::fixture_artifact_with_entries(
                stale_bif_abi,
                "rec_mutual",
                function_name,
                arity,
                |identity| fixture.entries.get(&identity.entry_label()).copied(),
            );
        assert_eq!(
            fallback_module.metadata.source_identity, fixture.module.metadata.source_identity,
            "typed rejection must preserve the exact raw-BEAM generation"
        );
        let fallback_hook = retained_test_hook(&bif_table, fallback_registration);
        fallback_hook.sync_epoch(&epoch);
        let fallback = match fallback_hook.install_static_entry(
            &fallback_module,
            Some(&fallback_module),
            &fallback_function,
            fallback_arity,
            &bif_table,
            &epoch,
        ) {
            StaticEntryInstall::NonNative(reason @ StaticEntryFallback::BifInventory { .. }) => {
                reason
            }
            outcome => panic!("BIF-incompatible retained SCC must be fallback: {outcome:?}"),
        };
        fallback_hook.record_static_fallback(
            &fallback_module,
            &fallback_function,
            fallback_arity,
            fallback,
        );
        let mut fallback_regs = args.to_vec();
        let mut fallback_fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &fallback_hook,
                &fallback_module,
                &fallback_function,
                fallback_arity,
                &mut fallback_regs,
                &bif_table,
                &mut fallback_fcalls,
                false,
                None,
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert_eq!(
            fallback_fcalls, BUDGET,
            "typed SCC rejection must leave bytecode's budget untouched"
        );

        let (bytecode_result, bytecode_reductions) = retained_bytecode_execution(
            &fallback_module,
            &fallback_function,
            fallback_arity,
            args,
            &bif_table,
            BUDGET,
        );
        assert_eq!(retained_result, bytecode_result);
        assert_eq!(
            retained_reductions, bytecode_reductions,
            "retained {function_name}/{arity} and typed bytecode fallback must \
             charge the same recursive path"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_and_fused_execution_charge_typed_bytecode_paths() {
        assert_retained_recursive_reductions(
            "mf",
            1,
            &[Term::int(8)],
            NativeFunctionRole::FusedEntry,
        );
        assert_retained_recursive_reductions(
            "ta",
            1,
            &[Term::int(24)],
            NativeFunctionRole::FusedEntry,
        );
        let held = Term::tuple(vec![Term::int(11), Term::int(31)]);
        assert_retained_recursive_reductions(
            "hev",
            2,
            &[Term::int(24), held],
            NativeFunctionRole::FusedEntry,
        );
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_native_resume(function_name: &str, args: &[Term]) {
        const SLOT_BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let arity = args.len() as u32;
        let fixture = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(fixture.role, NativeFunctionRole::FusedEntry);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, fixture.registration);
        hook.sync_epoch(&epoch);
        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        assert!(
            hook.static_entries.borrow().len() > 1,
            "{function_name}/{arity} must publish its complete retained SCC"
        );
        assert!(hook.cache.borrow().compiled.is_empty());
        let key = cache_key(fixture.module.as_ref(), &fixture.function, fixture.arity);
        assert!(
            hook.static_entries
                .borrow()
                .get(&key)
                .and_then(StaticBoundEntry::native_recursion_sites)
                .is_some_and(|sites| !sites.is_empty()),
            "{function_name}/{arity} must derive its exact retained continuation sites"
        );

        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("node atom");
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
        let mut retained_process = dreamvm_interp::Process::new(pid.clone());
        retained_process.set_args(args);
        retained_process.fcalls = SLOT_BUDGET;
        let resumes_before = static_entry_native_resumes();
        let completions_before = static_entry_native_completions();
        let before = retained_process.fcalls;
        let initial = dreamvm_interp::LeafJitHook::try_call(
            &hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut retained_process.x_regs,
            &bif_table,
            &mut retained_process.fcalls,
            true,
            Some(&fixture.module),
            &epoch,
            None,
        );
        let mut retained_reductions = before - retained_process.fcalls;
        let LeafJitOutcome::NativeRecursionYield {
            state: mut retained_state,
            sites: Some(retained_sites),
        } = initial
        else {
            panic!(
                "retained {function_name}/{arity} must park typed native state \
                 at its scheduler budget"
            );
        };
        assert!(!retained_sites.is_empty());
        let stale_state = retained_state.clone();
        let stale_regs = retained_process.x_regs.clone();
        let mut retained_yields = 1_usize;
        let retained_result = loop {
            retained_process.fcalls = SLOT_BUDGET;
            let before = retained_process.fcalls;
            let outcome = dreamvm_interp::LeafJitHook::resume_native_recursion(
                &hook,
                fixture.module.as_ref(),
                &retained_state,
                &mut retained_process.x_regs,
                &bif_table,
                &mut retained_process.fcalls,
                true,
                &epoch,
                None,
            );
            retained_reductions += before - retained_process.fcalls;
            match outcome {
                LeafJitOutcome::NativeRecursionYield { state, sites: None } => {
                    retained_state = state;
                    retained_yields += 1;
                }
                LeafJitOutcome::Ran(Ok(result)) => break result,
                _ => panic!("retained {function_name}/{arity} native resume failed"),
            }
            assert!(
                retained_yields < 100_000,
                "retained native recursion did not converge"
            );
        };

        let mut bytecode_process = dreamvm_interp::Process::new(pid);
        bytecode_process.set_args(args);
        bytecode_process.ip = fixture
            .module
            .resolve_function(&fixture.function, fixture.arity)
            .expect("fixture entry resolves");
        bytecode_process.fcalls = SLOT_BUDGET;
        let (bytecode_outcome, bytecode_reductions, bytecode_yields) = run_bytecode_slots(
            &mut bytecode_process,
            fixture.module.as_ref(),
            &bif_table,
            SLOT_BUDGET,
            0,
        );

        assert_eq!(
            retained_result,
            bytecode_outcome.expect("typed bytecode recursion completes"),
            "retained {function_name}/{arity} native resume result"
        );
        assert_eq!(
            retained_reductions, bytecode_reductions,
            "retained {function_name}/{arity} native resumes must preserve exact reductions: \
             retained_yields={retained_yields}, bytecode_yields={bytecode_yields}"
        );
        assert!(
            retained_yields > 2 && bytecode_yields > 2,
            "both executions must cross multiple scheduler slots: \
             retained={retained_yields}, bytecode={bytecode_yields}"
        );
        assert!(
            static_entry_native_resumes() >= resumes_before + retained_yields as u64,
            "every retained continuation slot must re-enter native code"
        );
        assert!(
            static_entry_native_completions() > completions_before,
            "the final retained resume must complete natively"
        );
        assert!(
            hook.cache.borrow().compiled.is_empty(),
            "static resume must not populate the dynamic JIT cache"
        );

        epoch.bump();
        let mut stale_regs = stale_regs;
        let mut stale_fcalls = SLOT_BUDGET;
        let stale_resumes_before = static_entry_native_resumes();
        assert!(matches!(
            dreamvm_interp::LeafJitHook::resume_native_recursion(
                &hook,
                fixture.module.as_ref(),
                &stale_state,
                &mut stale_regs,
                &bif_table,
                &mut stale_fcalls,
                true,
                &epoch,
                None,
            ),
            LeafJitOutcome::NotCompiled
        ));
        assert_eq!(
            stale_fcalls, SLOT_BUDGET,
            "an epoch transition must reject stale native state before charging it"
        );
        assert_eq!(
            static_entry_native_resumes(),
            stale_resumes_before,
            "an epoch transition must not enter stale retained text"
        );
        assert!(
            hook.static_entries.borrow().is_empty(),
            "an epoch transition retires the retained resume publication"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_self_and_mutual_recursion_resume_natively_across_slots() {
        assert_retained_recursive_native_resume("mf", &[Term::int(18)]);
        assert_retained_recursive_native_resume("mg", &[Term::int(18)]);
    }

    #[cfg(feature = "unsafe-jit")]
    fn retained_recursive_unwind_outcomes(
        function_name: &str,
        args: &[Term],
    ) -> (
        Result<Term, dreamvm_interp::InterpError>,
        Result<Term, dreamvm_interp::InterpError>,
    ) {
        const BUDGET: i32 = 100_000_000;

        let bif_table = Arc::new(BifTable::new());
        let arity = args.len() as u32;
        let fixture = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(fixture.role, NativeFunctionRole::FusedEntry);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, fixture.registration);
        hook.sync_epoch(&epoch);
        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        assert!(
            hook.static_entries.borrow().len() > 1,
            "{function_name}/{arity} publishes its complete retained SCC"
        );

        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("node atom");
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
        let mut process = dreamvm_interp::Process::new(pid);
        process.set_args(args);
        process.fcalls = BUDGET;
        let outcome = dreamvm_interp::LeafJitHook::try_call(
            &hook,
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &mut process.x_regs,
            &bif_table,
            &mut process.fcalls,
            false,
            Some(&fixture.module),
            &epoch,
            None,
        );
        let LeafJitOutcome::Unwound { frames } = outcome else {
            panic!("{function_name}/{arity} must unwind into bytecode continuations");
        };
        assert!(
            process.fcalls < BUDGET,
            "the completed native prefix must charge scheduler reductions"
        );
        assert!(
            !frames.is_empty(),
            "recursive miss must preserve every live native activation"
        );

        let resumed_outcome =
            resume_retained_unwind(&mut process, frames, fixture.module.as_ref(), &bif_table);
        let resumed_reductions = BUDGET - process.fcalls;

        let (bytecode_outcome, bytecode_reductions) = retained_bytecode_outcome(
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            args,
            &bif_table,
            BUDGET,
        );
        assert_eq!(
            resumed_reductions, bytecode_reductions,
            "retained {function_name}/{arity} native prefix and resumed bytecode \
             must charge the exact all-bytecode path"
        );
        (resumed_outcome, bytecode_outcome)
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_miss_preserves_exact_resumed_reductions() {
        let args = [Term::int(8), Term::int(1_i64 << 40)];
        let (resumed, bytecode) = retained_recursive_unwind_outcomes("deopt_ev", &args);
        assert_eq!(
            resumed.expect("overflow continuation completes"),
            bytecode.expect("all-bytecode overflow completes")
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_raise_preserves_exception_and_resumed_reductions() {
        let args = [
            Term::int(8),
            Term::atom("not_a_number".parse().expect("atom")),
        ];
        let (resumed, bytecode) = retained_recursive_unwind_outcomes("rev", &args);
        let Err(dreamvm_interp::InterpError::Exception(resumed)) = resumed else {
            panic!("retained rev/2 must raise a BEAM exception");
        };
        let Err(dreamvm_interp::InterpError::Exception(bytecode)) = bytecode else {
            panic!("all-bytecode rev/2 must raise a BEAM exception");
        };
        assert_eq!(
            resumed, bytecode,
            "retained unwind must preserve the exact bytecode exception"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_outcome_matches(
        actual: Result<Term, dreamvm_interp::InterpError>,
        expected: &Result<Term, dreamvm_interp::InterpError>,
        context: &str,
    ) {
        match (actual, expected) {
            (Ok(actual), Ok(expected)) => assert_eq!(actual, *expected, "{context}"),
            (
                Err(dreamvm_interp::InterpError::Exception(actual)),
                Err(dreamvm_interp::InterpError::Exception(expected)),
            ) => assert_eq!(actual, *expected, "{context}"),
            (actual, expected) => {
                panic!("{context}: outcome mismatch: actual={actual:?}, expected={expected:?}")
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_deopt_demotion(function_name: &str, args: &[Term]) {
        const BUDGET: i32 = 100_000_000;

        let bif_table = Arc::new(BifTable::new());
        let arity = args.len() as u32;
        let fixture = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(fixture.role, NativeFunctionRole::FusedEntry);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let hook = retained_test_hook(&bif_table, fixture.registration);
        hook.sync_epoch(&epoch);
        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        let publication_len = hook.static_entries.borrow().len();
        assert!(
            publication_len > 1,
            "{function_name}/{arity} publishes its complete retained SCC"
        );

        let (bytecode_outcome, bytecode_reductions) = retained_bytecode_outcome(
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            args,
            &bif_table,
            BUDGET,
        );

        let run_retained = |context: &str| {
            let node = "nonode@nohost"
                .parse::<erly_symbols::Atom>()
                .expect("node atom");
            let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
            let mut process = dreamvm_interp::Process::new(pid);
            process.set_args(args);
            process.fcalls = BUDGET;
            let outcome = dreamvm_interp::LeafJitHook::try_call(
                &hook,
                fixture.module.as_ref(),
                &fixture.function,
                fixture.arity,
                &mut process.x_regs,
                &bif_table,
                &mut process.fcalls,
                false,
                Some(&fixture.module),
                &epoch,
                None,
            );
            let LeafJitOutcome::Unwound { frames } = outcome else {
                panic!("{context} must unwind into bytecode");
            };
            let resumed =
                resume_retained_unwind(&mut process, frames, fixture.module.as_ref(), &bif_table);
            (resumed, BUDGET - process.fcalls)
        };

        for attempt in 0..JIT_DEOPT_DEMOTE_THRESHOLD {
            let context = format!("{function_name}/{arity} deopt attempt {attempt}");
            let (resumed, reductions) = run_retained(&context);
            assert_retained_outcome_matches(resumed, &bytecode_outcome, &context);
            assert_eq!(
                reductions, bytecode_reductions,
                "deopt attempt {attempt} must charge the all-bytecode path"
            );
            if attempt + 1 < JIT_DEOPT_DEMOTE_THRESHOLD {
                assert_eq!(
                    hook.static_entries.borrow().len(),
                    publication_len,
                    "the retained SCC stays complete before its demotion threshold"
                );
            }
        }

        assert!(
            hook.static_entries.borrow().is_empty(),
            "the threshold retires the complete retained SCC"
        );
        assert_eq!(hook.static_fallbacks.borrow().len(), publication_len);
        assert!(
            hook.static_fallbacks
                .borrow()
                .values()
                .all(|reason| *reason == StaticEntryFallback::RuntimeDeopt)
        );

        let mut fallback_regs = args.to_vec();
        let mut fallback_fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &hook,
                fixture.module.as_ref(),
                &fixture.function,
                fixture.arity,
                &mut fallback_regs,
                &bif_table,
                &mut fallback_fcalls,
                false,
                Some(&fixture.module),
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert_eq!(&fallback_regs[..args.len()], args);
        assert_eq!(fallback_fcalls, BUDGET);
        let (fallback_outcome, fallback_reductions) = retained_bytecode_outcome(
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &fallback_regs[..args.len()],
            &bif_table,
            fallback_fcalls,
        );
        assert_retained_outcome_matches(
            fallback_outcome,
            &bytecode_outcome,
            &format!("{function_name}/{arity} post-demotion fallback"),
        );
        assert_eq!(fallback_reductions, bytecode_reductions);

        epoch.bump();
        hook.sync_epoch(&epoch);
        assert!(
            hook.static_fallbacks.borrow().is_empty(),
            "epoch reset clears generation-local RuntimeDeopt state"
        );
        assert_eq!(
            hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        assert_eq!(hook.static_entries.borrow().len(), publication_len);

        let rebound_context = format!("{function_name}/{arity} rebound deopt");
        let (rebound_outcome, rebound_reductions) = run_retained(&rebound_context);
        assert_retained_outcome_matches(rebound_outcome, &bytecode_outcome, &rebound_context);
        assert_eq!(rebound_reductions, bytecode_reductions);
        assert_eq!(
            hook.static_entries.borrow().len(),
            publication_len,
            "one rebound miss remains below the fresh generation threshold"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_deopt_replay_matches_bytecode_until_group_demotion() {
        assert_retained_recursive_deopt_demotion(
            "deopt_ev",
            &[Term::int(8), Term::int(1_i64 << 40)],
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_exception_replay_matches_bytecode_until_group_demotion() {
        assert_retained_recursive_deopt_demotion(
            "rev",
            &[
                Term::int(8),
                Term::atom("not_a_number".parse().expect("atom")),
            ],
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_specialization_miss_preserves_budget_for_bytecode_replay() {
        const BUDGET: i32 = 4_000;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_accounting_fixture(&bif_table);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let retained_hook = retained_test_hook(&bif_table, fixture.registration);
        retained_hook.sync_epoch(&epoch);
        assert_eq!(
            retained_hook.install_static_entry(
                fixture.module.as_ref(),
                Some(fixture.module.as_ref()),
                &fixture.function,
                fixture.arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );

        let args = [Term::float(17.5), Term::float(24.5)];
        let mut retained_regs = args.to_vec();
        let mut retained_fcalls = BUDGET;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &retained_hook,
                fixture.module.as_ref(),
                &fixture.function,
                fixture.arity,
                &mut retained_regs,
                &bif_table,
                &mut retained_fcalls,
                false,
                Some(&fixture.module),
                &epoch,
                None,
            ),
            LeafJitOutcome::NotCompiled
        ));
        assert_eq!(
            &retained_regs[..args.len()],
            &args,
            "retained miss must restore the original bytecode arguments"
        );
        assert_eq!(
            retained_fcalls, BUDGET,
            "retained miss must not precharge the bytecode replay"
        );

        let (bytecode_result, bytecode_reductions) = retained_bytecode_execution(
            fixture.module.as_ref(),
            &fixture.function,
            fixture.arity,
            &args,
            &bif_table,
            BUDGET,
        );
        assert_eq!(bytecode_result, Term::float(42.0));
        assert!(
            bytecode_reductions > 0,
            "bytecode replay must own the executed-path reduction charge"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_publication_lifecycle(function_name: &str, arity: u32) {
        let bif_table = Arc::new(BifTable::new());
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact(
                bif_abi,
                "rec_mutual",
                function_name,
                arity,
            );
        let hook = retained_test_hook(&bif_table, registration);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        hook.sync_epoch(&epoch);

        let publish_exact = || {
            assert_eq!(
                hook.install_static_entry(
                    &module,
                    Some(&module),
                    &function,
                    arity,
                    &bif_table,
                    &epoch,
                ),
                StaticEntryInstall::Installed,
            );
            assert!(
                hook.static_entries.borrow().len() > 1,
                "{function_name}/{arity} publishes its complete recursive group"
            );
        };
        let retire = || {
            epoch.bump();
            hook.sync_epoch(&epoch);
            assert!(
                hook.static_entries.borrow().is_empty(),
                "an epoch transition retires every recursive publication"
            );
            assert!(
                hook.static_fallbacks.borrow().is_empty(),
                "generation-local fallback state retires with publication"
            );
        };

        let atoms = AtomTable::default();
        let replacement_source = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "delete_reload_target_v2",
            ))
            .expect("replacement fixture parses"),
            &TableLowerer(&atoms),
            bif_table.as_ref(),
        )
        .expect("replacement fixture lowers");
        let mut replacement = module.clone();
        replacement.metadata.source_identity = replacement_source.metadata.source_identity;

        epoch.bump();
        assert_eq!(
            hook.install_static_entry(
                &module,
                Some(&module),
                &function,
                arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::EpochChanged,
            "a transition during graph admission must retry without publication"
        );
        assert!(hook.static_entries.borrow().is_empty());

        publish_exact();
        retire();
        assert!(matches!(
            hook.install_static_entry(
                &module,
                Some(&replacement),
                &function,
                arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::NonNative(StaticEntryFallback::Generation {
                current: Some(_),
                ..
            })
        ));
        assert!(
            hook.static_entries.borrow().is_empty(),
            "reload cannot republish the retained old generation"
        );

        retire();
        publish_exact();
        retire();
        assert!(matches!(
            hook.install_static_entry(&module, None, &function, arity, &bif_table, &epoch,),
            StaticEntryInstall::NonNative(StaticEntryFallback::Generation { current: None, .. })
        ));
        assert!(
            hook.static_entries.borrow().is_empty(),
            "delete cannot republish the generation moved to old"
        );

        retire();
        publish_exact();
        let retired_targets: Vec<_> = hook
            .static_entries
            .borrow()
            .values()
            .map(StaticBoundEntry::target)
            .collect();
        let retired_contexts: HashSet<_> = retired_targets
            .iter()
            .map(|target| target.target.code_ctx as usize)
            .collect();
        retire();
        publish_exact();
        let rebound_contexts: HashSet<_> = hook
            .static_entries
            .borrow()
            .values()
            .map(|entry| entry.code_ctx() as usize)
            .collect();
        assert!(
            retired_contexts.is_disjoint(&rebound_contexts),
            "purge epoch must rebuild generation-owned recursive contexts"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_publication_retires_across_code_transitions() {
        assert_retained_recursive_publication_lifecycle("ta", 1);
        assert_retained_recursive_publication_lifecycle("hev", 2);
    }

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_TEST_UNWINDS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_OLD_GENERATION_ATTEMPTS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_CONCURRENT_ATTEMPTS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_unwind_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_TEST_UNWINDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_UNWIND as u64
    }

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_old_generation_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_OLD_GENERATION_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_OK as u64
    }

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_concurrent_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_CONCURRENT_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_OK as u64
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn concurrent_retained_publication_stays_scheduler_local_and_generation_owned() {
        const SCHEDULERS: usize = 4;

        let bif_table = Arc::new(BifTable::new());
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact_with_entry(
                bif_abi,
                "trace_events",
                "add",
                2,
                retained_concurrent_entry,
            );
        assert!(matches!(
            module.metadata.source_identity,
            dreamvm_ir::BeamSourceIdentity::RawBeam(_)
        ));

        let module = Arc::new(module);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let phases = Arc::new(std::sync::Barrier::new(SCHEDULERS));
        let attempts_before =
            RETAINED_CONCURRENT_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed);

        let observations = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(SCHEDULERS);
            for scheduler in 0..SCHEDULERS {
                let bif_table = Arc::clone(&bif_table);
                let module = Arc::clone(&module);
                let epoch = Arc::clone(&epoch);
                let phases = Arc::clone(&phases);
                let function = function.clone();
                handles.push(scope.spawn(move || {
                    let hook = retained_test_hook(&bif_table, registration);
                    hook.sync_epoch(&epoch);

                    phases.wait();
                    assert_eq!(
                        hook.install_static_entry(
                            module.as_ref(),
                            Some(module.as_ref()),
                            &function,
                            arity,
                            &bif_table,
                            &epoch,
                        ),
                        StaticEntryInstall::Installed,
                    );

                    let key = cache_key(module.as_ref(), &function, arity);
                    let (context_addr, target_addr) = {
                        let entries = hook.static_entries.borrow();
                        let entry = entries.get(&key).expect("retained entry is published");
                        let target = entry.target();
                        (entry.code_ctx() as usize, Arc::as_ptr(&target) as usize)
                    };
                    let slot_addr = {
                        let cache = hook.cache.borrow();
                        let slot = cache
                            .dispatch
                            .get(&key.mfa())
                            .expect("external retained entry publishes a dispatch slot");
                        assert!(!slot.is_trampoline());
                        assert_eq!(slot.generation(), epoch.load());
                        slot.addr()
                    };

                    // Keep every publication live before any scheduler executes it.
                    phases.wait();
                    let mut x_regs = vec![Term::int(scheduler as i64), Term::int(100)];
                    let mut fcalls = 100;
                    match dreamvm_interp::LeafJitHook::try_call(
                        &hook,
                        module.as_ref(),
                        &function,
                        arity,
                        &mut x_regs,
                        &bif_table,
                        &mut fcalls,
                        false,
                        Some(&module),
                        &epoch,
                        None,
                    ) {
                        LeafJitOutcome::Ran(Ok(value)) => {
                            assert_eq!(value, Term::int(scheduler as i64));
                        }
                        _ => panic!("retained entry must execute"),
                    }

                    // Keep every hook alive until every retained entry has run.
                    phases.wait();
                    (context_addr, target_addr, slot_addr)
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("scheduler publication succeeds"))
                .collect::<Vec<_>>()
        });

        assert_eq!(
            RETAINED_CONCURRENT_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed)
                - attempts_before,
            SCHEDULERS as u64,
        );
        let contexts: HashSet<_> = observations
            .iter()
            .map(|&(context, _, _)| context)
            .collect();
        let targets: HashSet<_> = observations.iter().map(|&(_, target, _)| target).collect();
        let slots: HashSet<_> = observations.iter().map(|&(_, _, slot)| slot).collect();
        assert_eq!(contexts.len(), SCHEDULERS);
        assert_eq!(targets.len(), SCHEDULERS);
        assert_eq!(slots.len(), SCHEDULERS);
        assert_eq!(
            Arc::strong_count(&epoch),
            1,
            "dropping every scheduler hook releases its generation owners"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_concurrent_retained_recursive_publication(
        function_name: &str,
        arity: u32,
        args: fn() -> Vec<Term>,
    ) {
        const BUDGET: i32 = 100_000_000;
        const SCHEDULERS: usize = 4;

        let bif_table = Arc::new(BifTable::new());
        let fixture = retained_recursive_accounting_fixture(&bif_table, function_name, arity);
        assert_eq!(fixture.role, NativeFunctionRole::FusedEntry);
        let expected_group_len = fixture.entries.len();
        let module = Arc::clone(&fixture.module);
        let registration = fixture.registration;
        let function = fixture.function.clone();
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let phases = Arc::new(std::sync::Barrier::new(SCHEDULERS));

        let observations = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(SCHEDULERS);
            for _ in 0..SCHEDULERS {
                let bif_table = Arc::clone(&bif_table);
                let module = Arc::clone(&module);
                let epoch = Arc::clone(&epoch);
                let phases = Arc::clone(&phases);
                let function = function.clone();
                handles.push(scope.spawn(move || {
                    let args = args();
                    let (expected_result, _) = retained_bytecode_execution(
                        module.as_ref(),
                        &function,
                        arity,
                        &args,
                        &bif_table,
                        BUDGET,
                    );
                    let hook = retained_test_hook(&bif_table, registration);
                    hook.sync_epoch(&epoch);

                    phases.wait();
                    assert_eq!(
                        hook.install_static_entry(
                            module.as_ref(),
                            Some(module.as_ref()),
                            &function,
                            arity,
                            &bif_table,
                            &epoch,
                        ),
                        StaticEntryInstall::Installed,
                    );
                    let (contexts, local_contexts, targets) = {
                        let entries = hook.static_entries.borrow();
                        assert_eq!(
                            entries.len(),
                            expected_group_len,
                            "every scheduler publishes the complete {function_name}/{arity} group"
                        );
                        assert!(entries.values().all(|entry| {
                            entry.recursive() && entry.scc_group().len() == expected_group_len
                        }));
                        let contexts = entries
                            .values()
                            .map(|entry| entry.code_ctx() as usize)
                            .collect::<HashSet<_>>();
                        let local_contexts = entries
                            .values()
                            .flat_map(StaticBoundEntry::local_contexts_for_test)
                            .copied()
                            .collect::<HashSet<_>>();
                        let targets = entries
                            .values()
                            .map(|entry| Arc::as_ptr(&entry.target()) as usize)
                            .collect::<HashSet<_>>();
                        assert_eq!(contexts.len(), expected_group_len);
                        assert_eq!(targets.len(), expected_group_len);
                        assert!(
                            !local_contexts.is_empty(),
                            "the retained recursive graph includes its fused local body"
                        );
                        (contexts, local_contexts, targets)
                    };

                    phases.wait();
                    let mut x_regs = args;
                    let mut fcalls = BUDGET;
                    match dreamvm_interp::LeafJitHook::try_call(
                        &hook,
                        module.as_ref(),
                        &function,
                        arity,
                        &mut x_regs,
                        &bif_table,
                        &mut fcalls,
                        false,
                        Some(&module),
                        &epoch,
                        None,
                    ) {
                        LeafJitOutcome::Ran(Ok(result)) => {
                            assert_eq!(result, expected_result);
                        }
                        _ => panic!("retained {function_name}/{arity} must execute"),
                    }
                    assert!(fcalls < BUDGET);

                    phases.wait();
                    (contexts, local_contexts, targets)
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("scheduler publication succeeds"))
                .collect::<Vec<_>>()
        });

        let graph_width = observations[0].0.len() + observations[0].1.len();
        assert!(
            observations
                .iter()
                .all(|(contexts, locals, _)| contexts.len() + locals.len() == graph_width)
        );
        let all_contexts = observations
            .iter()
            .flat_map(|(contexts, locals, _)| contexts.iter().chain(locals))
            .copied()
            .collect::<HashSet<_>>();
        assert_eq!(
            all_contexts.len(),
            graph_width * SCHEDULERS,
            "each scheduler owns a disjoint complete recursive context graph"
        );
        let all_targets = observations
            .iter()
            .flat_map(|(_, _, targets)| targets)
            .copied()
            .collect::<HashSet<_>>();
        assert_eq!(all_targets.len(), expected_group_len * SCHEDULERS);
        assert_eq!(
            Arc::strong_count(&epoch),
            1,
            "dropping every scheduler hook releases each recursive graph owner"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn concurrent_retained_recursive_publication_owns_complete_local_graphs() {
        assert_concurrent_retained_recursive_publication("ta", 1, || vec![Term::int(24)]);
        assert_concurrent_retained_recursive_publication("hev", 2, || {
            let held = Term::tuple(vec![Term::int(11), Term::int(31)]);
            vec![Term::int(9), held]
        });
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_recursive_deopt_retirement(function_name: &str, arity: u32) {
        let bif_table = Arc::new(BifTable::new());
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact_with_entry(
                bif_abi,
                "rec_mutual",
                function_name,
                arity,
                retained_unwind_entry,
            );
        let hook = retained_test_hook(&bif_table, registration);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        hook.sync_epoch(&epoch);
        assert_eq!(
            hook.install_static_entry(
                &module,
                Some(&module),
                &function,
                arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
        );
        let publication_len = hook.static_entries.borrow().len();
        assert!(
            publication_len > 1,
            "{function_name}/{arity} publishes its complete retained group"
        );

        let owned_module = Arc::new(module.clone());
        let unwind_before = RETAINED_TEST_UNWINDS.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..JIT_DEOPT_DEMOTE_THRESHOLD {
            let mut x_regs = vec![Term::int(1); arity as usize];
            let mut fcalls = 100;
            assert!(matches!(
                dreamvm_interp::LeafJitHook::try_call(
                    &hook,
                    &module,
                    &function,
                    arity,
                    &mut x_regs,
                    &bif_table,
                    &mut fcalls,
                    false,
                    Some(&owned_module),
                    &epoch,
                    None,
                ),
                LeafJitOutcome::Unwound { .. }
            ));
        }

        assert!(
            hook.static_entries.borrow().is_empty(),
            "deopt threshold retires the complete retained publication"
        );
        assert_eq!(hook.static_fallbacks.borrow().len(), publication_len);
        assert!(
            hook.static_fallbacks
                .borrow()
                .values()
                .all(|reason| *reason == StaticEntryFallback::RuntimeDeopt),
            "every retired member carries typed bytecode fallback"
        );
        let mut x_regs = vec![Term::int(1); arity as usize];
        let mut fcalls = 100;
        let unwind_after_demotion =
            RETAINED_TEST_UNWINDS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            unwind_after_demotion - unwind_before,
            u64::from(JIT_DEOPT_DEMOTE_THRESHOLD),
        );
        assert!(
            matches!(
                dreamvm_interp::LeafJitHook::try_call(
                    &hook,
                    &module,
                    &function,
                    arity,
                    &mut x_regs,
                    &bif_table,
                    &mut fcalls,
                    false,
                    Some(&owned_module),
                    &epoch,
                    None,
                ),
                LeafJitOutcome::InterpreterOnly
            ),
            "a demoted generation cannot re-enter retained text"
        );
        assert_eq!(
            RETAINED_TEST_UNWINDS.load(std::sync::atomic::Ordering::Relaxed),
            unwind_after_demotion,
            "typed fallback must not invoke the retained entry again"
        );

        epoch.bump();
        hook.sync_epoch(&epoch);
        assert!(hook.static_fallbacks.borrow().is_empty());
        assert_eq!(
            hook.install_static_entry(
                &module,
                Some(&module),
                &function,
                arity,
                &bif_table,
                &epoch,
            ),
            StaticEntryInstall::Installed,
            "epoch reset permits a fresh generation-owned binding"
        );
        assert_eq!(hook.static_entries.borrow().len(), publication_len);
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_deopt_retires_complete_publication_until_epoch_reset() {
        assert_retained_recursive_deopt_retirement("ta", 1);
        assert_retained_recursive_deopt_retirement("hev", 2);
    }

    #[cfg(feature = "unsafe-jit")]
    fn assert_retained_old_generation_falls_back(
        function_name: &str,
        arity: u32,
        args: &[Term],
        expected: Term,
    ) {
        let bif_table = Arc::new(BifTable::new());
        let bif_abi = crate::static_catalog::static_bif_abi_fingerprint(&bif_table)
            .expect("dense test BIF table");
        let (module, registration, function, arity) =
            crate::static_catalog::tests::fixture_artifact_with_entry(
                bif_abi,
                "rec_mutual",
                function_name,
                arity,
                retained_old_generation_entry,
            );
        let hook = retained_test_hook(&bif_table, registration);
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        hook.sync_epoch(&epoch);

        let replacement_source = lower(
            &parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "delete_reload_target_v2",
            ))
            .expect("replacement fixture parses"),
            &TableLowerer(&AtomTable::default()),
            bif_table.as_ref(),
        )
        .expect("replacement fixture lowers");
        let mut current = module.clone();
        current.metadata.source_identity = replacement_source.metadata.source_identity;
        let dreamvm_ir::BeamSourceIdentity::RawBeam(artifact_generation) =
            module.metadata.source_identity
        else {
            panic!("retained fixture must preserve raw BEAM identity");
        };
        let dreamvm_ir::BeamSourceIdentity::RawBeam(current_generation) =
            current.metadata.source_identity
        else {
            panic!("replacement fixture must preserve raw BEAM identity");
        };
        assert_ne!(
            artifact_generation, current_generation,
            "old and committed current generations must name different raw BEAM bytes"
        );

        let reason = match hook.install_static_entry(
            &module,
            Some(&current),
            &function,
            arity,
            &bif_table,
            &epoch,
        ) {
            StaticEntryInstall::NonNative(
                reason @ StaticEntryFallback::Generation {
                    artifact,
                    current: Some(current),
                },
            ) if artifact == artifact_generation && current == current_generation => reason,
            other => panic!("old retained generation must stay non-native, got {other:?}"),
        };
        hook.record_static_fallback(&module, &function, arity, reason);

        let attempts = RETAINED_OLD_GENERATION_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed);
        let owned_module = Arc::new(module);
        let mut x_regs = args.to_vec();
        let mut fcalls = 100;
        assert!(matches!(
            dreamvm_interp::LeafJitHook::try_call(
                &hook,
                &owned_module,
                &function,
                arity,
                &mut x_regs,
                &bif_table,
                &mut fcalls,
                false,
                Some(&owned_module),
                &epoch,
                None,
            ),
            LeafJitOutcome::InterpreterOnly
        ));
        assert_eq!(
            RETAINED_OLD_GENERATION_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed),
            attempts,
            "typed old-code fallback must not enter retained text"
        );

        let result = dreamvm_interp::call_function_shared_with_epoch_and_bif_table(
            owned_module,
            function,
            args,
            &bif_table,
            epoch,
        )
        .expect("the exact old generation remains executable as bytecode");
        assert_eq!(result, expected, "old bytecode must match pinned C BEAM");
        assert_eq!(
            RETAINED_OLD_GENERATION_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed),
            attempts,
            "old bytecode execution must not re-enter retained text"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn retained_recursive_old_generations_execute_exact_bytecode_without_native_reentry() {
        assert_retained_old_generation_falls_back("ta", 1, &[Term::int(9)], Term::int(9));

        let held = Term::tuple(vec![
            Term::int(4),
            Term::cons(Term::int(8), Term::cons(Term::int(15), Term::nil())),
        ]);
        assert_retained_old_generation_falls_back("hev", 2, &[Term::int(9), held.clone()], held);
    }

    /// S3d TRANSITIVE PURITY GATE (the ratified soundness invariant): a region
    /// only forms if EVERY function in the native-call/inline tree is pure
    /// (JIT-able Tier-1 ops only). An impure op ANYWHERE -- even two callees deep
    /// -- must reject the whole region so it stays interpreter-only, because
    /// S3d's deopt re-run-from-outermost would re-execute (re-send / re-mutate)
    /// an impure op. `region_inlinable` is the gate; with an unbounded budget it
    /// is also the S3d "native-callable" check, so this pins that the recursive
    /// `unsupported_name` walk catches a `Send` buried in a transitive callee.
    #[test]
    fn region_gate_rejects_a_transitively_impure_callee() {
        use dreamvm_ir::LabelOffsets;

        let atom = |s: &str| AtomIndex::pack(s.parse::<erly_symbols::Atom>().expect("atom"), 1, 0);
        let m = atom("puretree");
        let head = atom("head");
        let mid = atom("mid");
        let bad = atom("bad");

        // head/0 -> Call mid/0 -> Call bad/0 -> Send (impure, two levels deep).
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m.clone(),
                function: head.clone(),
                arity: 0,
            },
            Instruction::Label { n: 2 }, // head entry
            Instruction::Call {
                arity: 0,
                label: Label(4),
            },
            Instruction::Return,
            Instruction::Label { n: 3 },
            Instruction::FuncInfo {
                module: m.clone(),
                function: mid.clone(),
                arity: 0,
            },
            Instruction::Label { n: 4 }, // mid entry
            Instruction::Call {
                arity: 0,
                label: Label(6),
            },
            Instruction::Return,
            Instruction::Label { n: 5 },
            Instruction::FuncInfo {
                module: m.clone(),
                function: bad.clone(),
                arity: 0,
            },
            Instruction::Label { n: 6 }, // bad entry
            Instruction::Send,           // <-- the impure op the gate must catch
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            m,
            vec![
                FunctionIr {
                    name: head.clone(),
                    arity: 0,
                    entry: Label(2),
                },
                FunctionIr {
                    name: mid,
                    arity: 0,
                    entry: Label(4),
                },
                FunctionIr {
                    name: bad,
                    arity: 0,
                    entry: Label(6),
                },
            ],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head_ir = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head_ir);
        let mut stack = vec![(head_ir.name.clone(), head_ir.arity)];
        // Unbounded budget == the S3d "native-callable" check (a native callee
        // may be any size, but must be pure + acyclic transitively).
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        let res = region_inlinable(
            &module,
            &label_map,
            &module.instructions[s..e],
            &mut stack,
            &mut budget,
            &no_native,
            true,
            false,
            &BifTable::new(),
        );
        assert_eq!(
            res,
            Err("Send"),
            "a Send two callees deep must reject the WHOLE region (transitive purity)"
        );

        // Sanity: the SAME tree without the impure op forms cleanly (proves the
        // rejection is caused by the impurity, not a structural walk bug).
        let mut instrs_ok = module.instructions.clone();
        // Replace the `Send` (index of bad's entry + 1) with a no-op Line.
        let bad_send_ip = *module.label_offsets.get(&Label(6)).expect("bad entry") + 1;
        assert!(matches!(instrs_ok[bad_send_ip], Instruction::Send));
        instrs_ok[bad_send_ip] = Instruction::Line { index: 0 };
        let module_ok = DreamModule::with_defaults(
            module.name.clone(),
            module.functions.clone(),
            instrs_ok,
            module.label_offsets.clone(),
        );
        let label_map_ok: HashMap<u32, &FunctionIr> =
            module_ok.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head_ok = &module_ok.functions[0];
        let (s2, e2) = function_instruction_range(&module_ok, head_ok);
        let mut stack2 = vec![(head_ok.name.clone(), head_ok.arity)];
        let mut budget2 = usize::MAX;
        assert_eq!(
            region_inlinable(
                &module_ok,
                &label_map_ok,
                &module_ok.instructions[s2..e2],
                &mut stack2,
                &mut budget2,
                &no_native,
                true,
                false,
                &BifTable::new(),
            ),
            Ok(()),
            "the impurity-free tree must form (the gate rejects impurity, not structure)"
        );
    }

    /// A process-dictionary BIF (`erlang:get/1`) is served by the interpreter's
    /// pdict intercept, which reads the live process pdict. The JIT's
    /// `shim_bif1` has only a `BifTable` handle (no process), so it would reach
    /// the misroute stub and raise `error:dream_pdict_misroute`. The admission
    /// gate must therefore reject any region containing a pdict BIF so it stays
    /// interpreter-only. Regression: before the gate, an escript boot under
    /// `unsafe-jit` emitted `dream_pdict_misroute` for `erlang:get/1` compiled
    /// into an otherwise JIT-shaped leaf.
    #[test]
    fn region_gate_rejects_a_pdict_bif() {
        use dreamvm_ir::{LabelOffsets, Operand, Register};

        let bif_table = BifTable::new();
        let get1 = bif_table
            .lookup("erlang", "get", 1)
            .expect("erlang:get/1 is a registered BIF");

        let atom = |s: &str| AtomIndex::pack(s.parse::<erly_symbols::Atom>().expect("atom"), 1, 0);
        let m = atom("pdictleaf");
        let f = atom("lookup");

        // lookup/1: X0 = erlang:get(X0); return. A leaf (no Call), Tier-1 shaped
        // except the Bif1 targets a pdict BIF -- the gate must reject it.
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m.clone(),
                function: f.clone(),
                arity: 1,
            },
            Instruction::Label { n: 2 }, // entry
            Instruction::Bif1 {
                fail: Label(0),
                bif: get1,
                a: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            m,
            vec![FunctionIr {
                name: f.clone(),
                arity: 1,
                entry: Label(2),
            }],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head);
        let mut stack = vec![(head.name.clone(), head.arity)];
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        assert_eq!(
            region_inlinable(
                &module,
                &label_map,
                &module.instructions[s..e],
                &mut stack,
                &mut budget,
                &no_native,
                true,
                false,
                &bif_table,
            ),
            Err("Bif1-pdict"),
            "a leaf calling erlang:get/1 must stay interpreter-only (pdict intercept)"
        );
    }

    /// `Trim` renumbers Y registers in the interpreter (`op_trim` lowers
    /// `y_top` by N so old Y(N..) becomes new Y(0..)), but the JIT used to
    /// lower it as a NO-OP -- so a region that trims and then touches a Y
    /// register read the WRONG slot natively (silent value divergence, a
    /// BEAM-compat violation). The admission gate must reject any trimming
    /// region so it stays interpreter-only. Regression for the latent leaf
    /// mismatch found during the recursion-unwind Y-depth work (2026-07-02).
    #[test]
    fn region_gate_rejects_a_trimming_region() {
        use dreamvm_ir::{LabelOffsets, Operand, Register};

        let atom = |s: &str| AtomIndex::pack(s.parse::<erly_symbols::Atom>().expect("atom"), 1, 0);
        let m = atom("trimleaf");
        let f = atom("shifty");

        // shifty/1: allocate 2; Y1=X0; Y0=X0; trim 1; X0=Y0; deallocate 1;
        // return. Interp: after `trim 1`, Y0 IS the old Y1 -- the no-op JIT
        // lowering would read the old Y0 instead.
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m.clone(),
                function: f.clone(),
                arity: 1,
            },
            Instruction::Label { n: 2 }, // entry
            Instruction::Allocate {
                stack_need: 2,
                live: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::Trim {
                words: 1,
                remaining: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            m,
            vec![FunctionIr {
                name: f.clone(),
                arity: 1,
                entry: Label(2),
            }],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head);
        let mut stack = vec![(head.name.clone(), head.arity)];
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        assert_eq!(
            region_inlinable(
                &module,
                &label_map,
                &module.instructions[s..e],
                &mut stack,
                &mut budget,
                &no_native,
                true,
                false,
                &BifTable::new(),
            ),
            Err("Trim-y-renumber"),
            "a trimming region must stay interpreter-only (Y renumbering unmodelled)"
        );
    }

    /// A poisoned `JitCompiler` must reject every subsequent compile request
    /// with [`JitError::CompilerPoisoned`] -- never running another
    /// `finalize_definitions` through the shared `JITModule` that an earlier
    /// mid-finalize panic may have left inconsistent. This is the
    /// BEAM-compat backstop: a half-applied relocation or dangling `FuncId`
    /// could silently corrupt the next compile, so the only sound choice is
    /// to degrade every subsequent compile on this thread to interpreter.
    ///
    /// Production code poisons the compiler on a real
    /// `JITModule::finalize_definitions` panic. The historical trigger (the
    /// x86_64 PC-rel32 overflow under ASLR + parallel load) is closed by the
    /// contiguous arena reservation, and no remaining trigger can be
    /// reproduced deterministically in a unit test, so
    /// [`JitCompiler::poison_for_test`] flips the flag directly -- the flag
    /// is private and the transition is otherwise only set inside
    /// [`JitCompiler::compile_function_with_ext`] when
    /// [`JitError::FinalizePanicked`] is returned.
    #[test]
    fn poisoned_compiler_degrades_subsequent_compiles_to_interpreter() {
        use dreamvm_ir::LabelOffsets;

        let bif_table = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("JitCompiler::new");

        // Sanity: before poisoning, a compile of a non-existent function
        // fails with FunctionNotFound, NOT CompilerPoisoned -- the poison
        // gate is what we are testing, not the function-lookup.
        let atom = AtomIndex::pack(
            "no_such_function"
                .parse::<erly_symbols::Atom>()
                .expect("atom"),
            1,
            0,
        );
        let module_name = AtomIndex::pack(
            "no_such_module"
                .parse::<erly_symbols::Atom>()
                .expect("atom"),
            1,
            0,
        );
        let module = DreamModule::with_defaults(
            module_name,
            Vec::new(),
            Vec::new(),
            LabelOffsets::default(),
        );
        match compiler.compile_function(&module, atom.clone(), 0) {
            Err(JitError::FunctionNotFound { .. }) => {}
            Err(other) => panic!("pre-poison failure must be FunctionNotFound, got {other:?}"),
            Ok(_) => panic!("pre-poison compile must fail on an empty module"),
        }

        // Flip the poisoned flag (the production transition is set inside
        // `compile_function_with_ext` on `JitError::FinalizePanicked`).
        compiler.poison_for_test();

        // Every subsequent compile must short-circuit with CompilerPoisoned,
        // WITHOUT touching the shared JITModule (which may now be corrupt).
        match compiler.compile_function(&module, atom, 0) {
            Err(JitError::CompilerPoisoned) => {}
            Err(other) => panic!("poisoned compiler must return CompilerPoisoned, got {other:?}"),
            Ok(_) => panic!("poisoned compiler must not compile"),
        }
    }
}
