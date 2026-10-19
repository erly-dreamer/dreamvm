//! Lexical call contracts for DREAM's selected BIF inventory.
//!
//! A stateless `#[bif]` body receives a call-bounded [`NativeCall`] and
//! [`BifArgs`]. Each [`TermRef`] lends one value through the destination's
//! scoped owner; it cannot escape the call or acquire independent heap ownership.
//! Process effects, traps, and publication remain in their owning runtime
//! layers. This crate supplies only the lexical projection and descriptor
//! vocabulary used by the canonical BIF macro.

use erly_symbols::Atom;

mod cost;
mod declaration;
mod introspection;
mod kernel;
mod nif_load_process;
mod nif_load_term;
mod nif_resource_callback;
#[doc(hidden)]
pub mod scheduler_thread;
mod selected;

pub use cost::{
    BIF_COST_LIST_CELL_LIMIT, BifCostMetadata, BifCostPole, BifSchedule, BifVisibility,
    DeclaredBifCostKind, DeclaredBifCostProvenance, EmbeddedBifCost, EmbeddedBifCostOverlay,
    NativeAuthoringSurface, ReductionChargeOwner, ResolvedBifCostProvenance,
};
pub use declaration::BifDeclaration;
pub use introspection::{MemoryStats, ProcessSummary};
pub use kernel::{KernelMask, Sig};
pub use nif_load_process::{NifCallOutcome, NifLoadProcessEnv, ProcessIndependentNifEnv};
#[doc(hidden)]
pub use nif_load_term::{
    FragmentBigIntSign, FunKind, NifCallDocumentView, NifCallFlatList, NifCallTermDocument,
    NifLoadFunHeader, NifLoadTermDocument, NifLoadTermDocumentCapacityFailure,
    NifLoadTermDocumentCapacityRequest, NifLoadTermDocumentParts, NifLoadTermDocumentProgress,
    NifLoadTermDocumentRejection, NifLoadTermDocumentSession, NifLoadTermDocumentSessionRejection,
    NifLoadTermNode, NifLoadTermNodeId, NifLoadTermNodeKind, NifLoadTermRange, bigint_from_limbs,
};
pub use nif_resource_callback::{NifResourceAtomAdmissionFailure, NifResourceCallbackEnv};
pub use selected::{
    BifArgAccessRejection, BifArgs, BifCostFn, BifCostModel, BifFn, BifRegistration, ExceptionSpec,
    LexicalBoundedMapField, LexicalMagicRef, LexicalNodeContainer, MapLookupRejection, MapValueRef,
    NativeBuild, NativeBuilt, NativeCall, NativeCallBackend, NativeCallBackendRejection,
    NativeCallBrand, NativeCallInstallRejection, NativeCallRetirementIncidentRejection,
    NativeExitBuild, NativeOutcome, NativePinned, RegionSetBoundedMapProjection,
    RegionSetIntegerSignMagnitude, RegionSetListVisit, RegionSetTermWalkControl,
    RegionSetTermWalkEdge, RegionSetTermWalkVisit, RegionTermRefPairVisitor, RegionTermRefVisitor,
    RegisterCause, ResolvedBifCost, TermNumber, TermRef, TermRefListItem, TermRefWalkEvent,
    TermScope, TermScopeBackend, bif_cost_arg_len, resolve_bif_cost, resolve_bif_cost_for_pole,
    take_pending_badfield_record,
};

/// Opaque VM-membership proof retained by Rustler `LocalPid`.
///
/// This deliberately does not expose [`dreamvm_term::VmIdentityDomain`]:
/// ordinary native and NIF authors can validate a PID's membership but cannot
/// recover minting, classification, or node-lifecycle authority from one
/// genuine local handle.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalPidDomain(dreamvm_term::VmIdentityDomain);

impl LocalPidDomain {
    /// Create an independent membership scope for a constructed runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn new() -> Self {
        Self(dreamvm_term::VmIdentityDomain::new())
    }

    /// Narrow a runtime-owned VM domain to local-PID membership authority.
    #[doc(hidden)]
    #[must_use]
    pub fn from_vm_domain(domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self(domain)
    }

    /// Whether two membership proofs name the same VM.
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        self.0.same_vm(&other.0)
    }

    /// Whether `pid` is an internal PID minted by this exact VM.
    #[must_use]
    pub fn contains(&self, pid: &dreamvm_term::Pid) -> bool {
        pid.local_parts(&self.0).is_some()
    }
}

/// A per-Scheduler view of the loaded-module export table that
/// `erlang:function_exported/3` queries.
///
/// The concrete implementation is `dreamvm-bif-erlang`'s `ExportRegistry`.
/// Runtime `ProcessState` owns the shared lookup and exposes it to BIF bodies
/// through scoped resident operations, so cross-module queries need no
/// process-wide static. The standalone reference `ProcessTable` composes the
/// same state. The trait lives here so process state need not depend on the BIF
/// crate that implements it.
pub trait ExportLookup: Send + Sync {
    /// Return `true` when `(module, function, arity)` is exported by some
    /// currently-loaded module on this Scheduler. The keys are `Atom` (already
    /// interned, pointer-hashed) so lookup neither allocates nor walks a
    /// `String` byte-by-byte.
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool;

    /// Return whether the active code index contains an export entry for MFA.
    ///
    /// This is deliberately distinct from [`Self::is_exported`]. An ETF
    /// `EXPORT_EXT` may name an inactive error-handler stub created by a loaded
    /// module's import table or by an earlier trusted decode. Such an entry is
    /// accepted by safe external-term decoding without making
    /// `function_exported/3` true.
    fn is_etf_export_entry_active(&self, _module: &Atom, _function: &Atom, _arity: u32) -> bool {
        false
    }

    /// Add decoded external MFAs to the staging code index.
    ///
    /// Trusted external-term decoding creates error-handler stubs, but the
    /// active index must not observe them until a successful code-index commit.
    fn stage_etf_export_entries(&self, _entries: &[(Atom, Atom, u32)]) {}

    /// Commit the current staging export-entry table, also adding the supplied
    /// module imports/exports to the new active view.
    ///
    /// The table is monotonic: deletion and purge never remove these entries.
    /// Callers invoke this only at successful code-index flip seams.
    fn commit_etf_export_entries(&self, _entries: &[(Atom, Atom, u32)]) {}

    /// Register a newly-loaded module's exports so subsequent
    /// `function_exported/3` calls see them.
    ///
    /// The slot-end registration site runs after the current scheduler slot
    /// completes. The in-slot autoload path also calls this, so an autoload
    /// triggered mid-slot makes the freshly-loaded module's exports visible
    /// before the slot ends, matching OTP's eager visibility for a same-slot
    /// `function_exported/3` follow-up.
    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]);

    /// Register the COMPLETE function set (exported + local) of a loaded
    /// module so `trace_pattern/3` can enumerate it.
    ///
    /// `erlang:trace_pattern({M,'_','_'}, ...)` returns the count of functions
    /// the breakpoint matched. With `[local]` (or a `[call_count]` breakpoint)
    /// the match covers ALL functions in the module; the default `global`
    /// scope covers only the exported subset (which `register_module_exports`
    /// already tracks). The full set is needed for the local/`call_count`
    /// enumeration and for `{M,F,'_'}` arity-wildcard counts over locals.
    ///
    /// Default no-op so the empty / mock registries need not track it.
    fn register_module_functions(&self, _module: &Atom, _functions: &[(Atom, u32)]) {}

    /// Drop a module's exports (and full function set) when `code:delete/1`
    /// removes its current code generation, so `function_exported/3` returns
    /// `false` for it. OTP flips the answer on delete, before any purge.
    ///
    /// The mirror of [`register_module_exports`](Self::register_module_exports):
    /// called in-slot from the `code:delete` path so a same-slot
    /// `function_exported/3` query after the delete sees the removal before
    /// the slot ends, just as the register hook makes a freshly-loaded
    /// module's exports visible mid-slot.
    ///
    /// Default no-op so the empty and mock registries need not track it.
    fn unregister_module(&self, _module: &Atom) {}

    /// Snapshot the current callable functions covered by one trace operation.
    ///
    /// Each row retains canonical module and function identities. Local
    /// breakpoint operations include non-exported functions. A caller must
    /// validate its trace publication generation around this snapshot before
    /// publishing; this method does not install breakpoints or retain a reader.
    /// Empty registries return an empty snapshot. The callback debits the
    /// selected running slot before snapshot traversal and result admission.
    ///
    /// # Errors
    ///
    /// Returns an allocation refusal before any result or source mutation.
    fn matching_trace_functions(
        &self,
        _module: Option<&Atom>,
        _function: Option<&Atom>,
        _arity: Option<u32>,
        _include_locals: bool,
        _charge: &mut dyn FnMut(usize),
    ) -> Result<Vec<(Atom, Atom, u32)>, TraceFunctionSnapshotRejection> {
        Ok(Vec::new())
    }

    /// Count the functions a `trace_pattern` MFA-spec matches, the value
    /// `erlang:trace_pattern/3` returns.
    ///
    /// Each slot is `None` for the `'_'` wildcard:
    ///
    /// - `module = None` matches every loaded module (`{'_','_','_'}`, what
    ///   `cprof:start/0`, `eprof`, `fprof` and `tprof` all install).
    /// - `function = None` matches every function (`{M,'_','_'}`).
    /// - `function = Some(f), arity = None` matches every arity of `f`
    ///   (`{M,f,'_'}`).
    /// - `function = Some(f), arity = Some(a)` matches the single `{M,f,a}`
    ///   (0 or 1).
    /// - `include_locals = false` (the default `global` scope) counts only
    ///   exported functions; `true` (the `[local]` scope, also what
    ///   `[call_count]`/`[call_time]`/`[call_memory]` breakpoints use) counts
    ///   all functions.
    ///
    /// Returns `0` for a module that is not loaded, matching OTP.
    /// Default `0` so the empty / mock registries report no matches.
    fn count_matching_functions(
        &self,
        _module: Option<&Atom>,
        _function: Option<&Atom>,
        _arity: Option<u32>,
        _include_locals: bool,
    ) -> usize {
        0
    }
}

/// A callable-function snapshot could not reserve its exact result storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceFunctionSnapshotRejection {
    /// The immutable source remains published; no snapshot is returned.
    Allocation,
}

/// Why a trace-dialect match specification could not be validated.
///
/// The concrete compiler lives in the layer-7 ETS subsystem. This small
/// runtime-neutral error lets the layer-6 `trace_pattern` BIF preserve OTP's
/// distinction between malformed source and a native-stack safety refusal
/// without depending upward on that compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum TraceMatchSpecValidationError {
    /// The source is not a valid trace match specification.
    Invalid,
    /// Recursive compilation crossed the native-stack safety bound.
    SystemLimit,
}

/// The trace-pattern target whose compiler dialect applies.
///
/// OTP permits only the base trace forms for receive events, adds process
/// trace operations for send events, and adds call-only forms for function
/// and on-load patterns. Carrying that distinction through the runtime-neutral
/// validator prevents a lower-layer BIF from approximating the compiler rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum TraceMatchSpecTarget {
    /// A function or on-load trace pattern.
    Call,
    /// A send-event trace pattern.
    Send,
    /// A receive-event trace pattern.
    Receive,
}

/// Post-publication code barrier for trace-pattern mutations.
///
/// OTP's `trace_pattern` patches breakpoints into code behind a scheduled
/// code barrier, so a pattern takes effect for every subsequent call, even
/// from code already running when the pattern was set. DREAM's native code
/// regions skip the interpreter's observability hooks and re-check trace
/// authorities only at region entry and guarded external-call sites, so a
/// registry-only publication would leave an already-running region blind to
/// the new pattern. Runtime assembly installs the VM's code-generation bump
/// here; the trace-pattern BIFs invoke it after a successful publication so
/// the per-site epoch guards deopt stale regions to the interpreter, which
/// honors the new pattern immediately.
///
/// An `Arc` closure rather than a function pointer because the barrier
/// captures the owning VM's epoch handle.
#[doc(hidden)]
pub type TraceCodeBarrier = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Per-pool reduction-scaling knobs shared with `dreamvm-interp`.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Cost multiplier numerator (pool-scaled per BIF cost).
    const COST_MULTIPLIER_NUMERATOR: u32;
    /// Cost multiplier denominator. Conventionally greater than zero. Runtime
    /// scaling divides with `checked_div(..).unwrap_or(0)`, so a zero
    /// denominator yields cost 0 rather than panicking.
    ///
    /// To express a "free BIF" pool (no reduction charges), set
    /// [`COST_MULTIPLIER_NUMERATOR`](Self::COST_MULTIPLIER_NUMERATOR) to `0`;
    /// the saturating multiplication then produces zero regardless of the
    /// denominator, so no division is needed.
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

mod trace_admission;
#[doc(hidden)]
pub use trace_admission::{
    SelectedMetaTraceCallbackOwner, SelectedTraceAdmissionCohort, SelectedTraceAdmissionFailure,
    SelectedTracePublicationResult, SelectedTracerCallbackOperation, SelectedTracerCallbackResult,
};
