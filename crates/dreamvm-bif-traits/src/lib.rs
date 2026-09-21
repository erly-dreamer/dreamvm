//! Shared trait surface the native BIF crates build on.
//!
//! This crate provides the traits and types that built-in function (BIF)
//! implementations use to reach the executing process: the per-call
//! [`Env`]ironment a BIF body receives, the [`BifProcess`] hooks
//! higher-order BIFs call back through, the [`ExportLookup`] view behind
//! `erlang:function_exported/3`, and the [`SchedulingPolicy`] knobs that
//! scale BIF reduction charges.
//!
//! # Quick start
//!
//! A `#[bif(wants_env = true)]` body receives the executing process's
//! capabilities as `&mut dyn `[`EnvOps`]:
//!
//! ```no_run
//! use dreamvm_bif_traits::EnvOps;
//! use dreamvm_error::NativeOutcome;
//! use dreamvm_term::Term;
//!
//! fn echo_self_pid(env: &mut dyn EnvOps, _args: &[Term]) -> NativeOutcome {
//!     env.charge(1);
//!     let pid = env.self_pid();
//!     NativeOutcome::Return(Term::pid(pid.into()))
//! }
//! ```
//!
//! # Background: what a BIF is
//!
//! A BIF (built-in function) is a function implemented in native code that
//! BEAM code calls as if it were an ordinary Erlang function, for example
//! `erlang:hd/1` or `maps:get/2`. In OTP these live in C; in DREAM they are
//! written in Rust through the `#[bif]` macro and registered into a dispatch
//! table. The traits in this crate sit below the interpreter so the BIF
//! crates can name the per-call capabilities (process identity, reductions,
//! messaging, export lookups) without depending on the runtime crate that
//! owns the live process state. The interpreter (`dreamvm-interp`) supplies
//! the concrete implementations.
//!
//! # Main entry points
//!
//! - [`Env`] and [`EnvOps`]: the call context a BIF body receives; forwards
//!   identity, reduction charging, messaging, links, monitors, timers, atom
//!   interning, and point-in-time introspection.
//! - [`BifProcess`]: per-call hooks higher-order BIFs (`lists:map/2`,
//!   `maps:fold/3`) use to re-enter BEAM code and reach process effects.
//! - [`ExportLookup`]: the loaded-module export view behind
//!   `erlang:function_exported/3` and the match counts `erlang:trace_pattern/3`
//!   returns.
//! - [`SchedulingPolicy`]: per-pool reduction-cost scaling constants.
//! - [`NativeSpawner`]: the seam `dreamvm:spawn_native/2,3` issues native
//!   child spawns through.
//!
//! # Related crates
//!
//! - `dreamvm-bif-erlang`, `dreamvm-bif-maps`, `dreamvm-bif-lists`, and the
//!   other BIF crates consume these traits through the `#[bif]` macro.
//! - `dreamvm-interp` provides the concrete implementations: `ProcessImpl`
//!   implements [`BifProcess`] and its policy implements [`SchedulingPolicy`],
//!   and the interpreter's `ExportRegistry` implements [`ExportLookup`].
//! - `dreamvm-bif-macro` generates the dispatch wrappers that thread these
//!   traits into each BIF body.
//!
//! # Runtime stance
//!
//! Sans-io. The crate defines traits only; it holds no runtime, performs no
//! I/O, and constructs no async executor. The implementations live in the
//! runtime crates and carry their own I/O posture. The `tokio` dependency is
//! used solely for the bare `oneshot` future of the native-spawn reply
//! channel: awaiting it needs no reactor, so it resolves identically under a
//! multi-thread runtime and under the no-runtime boot path. Concrete
//! implementations are out of scope here by design.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::AppEnvLookupError;
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::{Pid, Ref, Term};
use erly_symbols::{Atom, NodeName};

mod env;
mod env_bif;
mod introspection;
mod kernel;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod native_spawn;
mod nif_load_term;
pub mod pole;
/// Rustler scheduler-context compatibility plumbing.
///
/// This module exists only to implement `rustler::thread::is_scheduler_thread`
/// and is not a general scheduler-thread API. DREAM-native code should use its
/// explicit [`EnvOps`] or process context instead.
#[doc(hidden)]
pub mod scheduler_thread;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected;
pub use env::{BifEnv, Env, Priority, RegisterError};
pub use env_bif::{EnvBifFn, EnvBifRegistration, EnvOps};
pub use introspection::{MemoryStats, ProcessSummary};
pub use kernel::{KernelMask, Sig};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use native_spawn::{
    NativeSpawnError, NativeSpawnFuture, NativeSpawnOrigin, NativeSpawnReply, NativeSpawner,
};
#[doc(hidden)]
pub use nif_load_term::{
    NifCallTermDocument, NifLoadBigIntSign, NifLoadFunHeader, NifLoadFunKind, NifLoadTermDocument,
    NifLoadTermDocumentParts, NifLoadTermNode, NifLoadTermNodeId, NifLoadTermNodeKind,
    NifLoadTermRange,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use nif_load_term::{
    NifLoadTermDocumentCapacityFailure, NifLoadTermDocumentCapacityRequest,
    NifLoadTermDocumentProgress, NifLoadTermDocumentRejection, NifLoadTermDocumentSession,
    NifLoadTermDocumentSessionRejection,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected::{
    BifArgAccessRejection, BifArgs, BifCostFn, BifCostModel, BifFn, BifRegistration, ExceptionSpec,
    LexicalMagicRef, LexicalNodeContainer, NativeBuild, NativeBuilt, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, NativeCallInstallRejection, NativeExitBuild,
    NativeOutcome, NativePinned, RegionTermRefPairVisitor, RegionTermRefVisitor, ResolvedBifCost,
    TermIntegerSignMagnitude, TermNumber, TermRef, TermRefListItem, TermRefListVisit,
    TermRefWalkControl, TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit, TermScope,
    TermScopeBackend, bif_cost_arg_len, resolve_bif_cost, resolve_bif_cost_for_pole,
};

/// Emit one selected stateless BIF item when the execution-word boundary is active.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_selected_stateless_bif {
    ($($item:tt)*) => { $($item)* };
}

/// Discard selected stateless BIF items outside the execution-word boundary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_selected_stateless_bif {
    ($($item:tt)*) => {};
}

/// Discard legacy stateless BIF items under the execution-word boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_legacy_stateless_bif {
    ($($item:tt)*) => {};
}

/// Emit one legacy stateless BIF item outside the execution-word boundary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_legacy_stateless_bif {
    ($($item:tt)*) => { $($item)* };
}

#[cfg(test)]
mod stateless_selector_tests {
    crate::__dreamvm_selected_stateless_bif! {
        const SELECTED_ACTIVE: bool = true;
    }
    crate::__dreamvm_legacy_stateless_bif! {
        const LEGACY_ACTIVE: bool = true;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_feature_emits_only_the_selected_item() {
        assert!(core::hint::black_box(SELECTED_ACTIVE));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn default_features_emit_only_the_legacy_item() {
        assert!(core::hint::black_box(LEGACY_ACTIVE));
    }
}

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

/// Pre-publication validation for a trace-dialect match specification.
///
/// Runtime assembly installs the one compiler-owned implementation into the
/// executing process context. The BIF invokes it before publishing an MFA,
/// event, or on-load pattern. A function pointer is sufficient because the
/// compiler is synchronous and owns no VM-specific mutable state.
#[doc(hidden)]
pub type TraceMatchSpecValidator =
    fn(&Term, TraceMatchSpecTarget) -> Result<(), TraceMatchSpecValidationError>;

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

/// Narrow VM-owned decoder used only by Rustler's `Env::binary_to_term`
/// methods.
///
/// The implementation owns atom admission and active-code lookup. It exposes
/// neither a process identity nor the general C NIF environment surface.
/// Module-load callbacks combine it with their real caller through
/// [`NifLoadProcessEnv`].
///
/// This is Rustler compatibility plumbing, not a preferred DREAM-native codec
/// API. Native BIFs should accept typed arguments through `dreamvm-nif`.
/// Runtime code that genuinely owns ETF bytes should use the option-aware
/// decoders in `dreamvm-etf`; BEAM code should call
/// `erlang:binary_to_term/1,2`.
#[doc(hidden)]
pub trait NifExternalTermDecoder {
    /// Decode one version-prefixed ETF term and report the exact input prefix
    /// consumed. `safe` selects Rustler/ERTS existing-atom and active-export
    /// checks; implementations return `None` for malformed or unsupported
    /// input.
    fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)>;

    /// Decode one version-prefixed ETF term into the immutable selected call
    /// document without materializing a legacy DREAM term.
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(std::sync::Arc<NifCallTermDocument>, usize)> {
        let _ = (data, safe);
        None
    }
}

/// Narrow VM-owned reference allocator used only by Rustler callback
/// environments.
///
/// Reference identity belongs to the VM, not to a calling process. Keeping
/// this operation separate from [`EnvOps`] lets a callback mint a term without
/// gaining the general process environment; module load combines it with the
/// bounded real-caller capability in [`NifLoadProcessEnv`].
///
/// This is Rustler compatibility plumbing, not a preferred DREAM-native API.
/// Native BIFs should mint references through [`EnvOps::make_ref`].
#[doc(hidden)]
pub trait NifReferenceMint {
    /// Mint one reference in the VM's canonical reference space.
    fn make_ref(&mut self) -> Ref;
}

/// Narrow process-bound environment for a Rustler module-load callback.
///
/// OTP runs a NIF library's `load` callback through `erts_pre_nif` with the
/// real process that called `load_nif/2`. This capability preserves that
/// process identity and the small set of high-level Rustler operations which
/// depend on it without exposing [`EnvOps`], a process table, or an ambient
/// current VM. Destructor and resource-`down` callbacks use a different
/// process-independent environment and must not reuse this seam.
///
/// The reference and external-term supertraits keep the already-shipped
/// initialization operations in the same exact-VM capability. This is
/// Rustler compatibility plumbing, not a DREAM-native callback API.
#[doc(hidden)]
pub trait NifLoadProcessEnv: NifReferenceMint + NifExternalTermDecoder {
    /// Return the process that called `load_nif/2`.
    fn self_pid(&self) -> Pid;
    /// Return the VM identity that binds retained Rustler local pids.
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// Admit one UTF-8 atom name into this VM.
    fn intern_atom(&mut self, name: &str) -> Result<Term, Exception>;
    /// Admit one Latin-1 atom name into this VM.
    fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<Atom, Exception>;
    /// Look up a Latin-1 atom without admitting it.
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;
    /// Normalize a pid owned by this VM and reject a foreign or remote pid.
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// Observe whether a local process is alive.
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// Resolve a process-only local registered name.
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;
    /// Deliver through exact Rustler `enif_send` process-call semantics.
    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool;
    /// Stage one source-free selected message for post-callback settlement.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn nif_send_selected(
        &mut self,
        target: &Pid,
        msg: std::sync::Arc<NifCallTermDocument>,
    ) -> bool {
        let _ = (target, msg);
        false
    }
}

/// Process-independent environment for a Rustler resource destructor.
///
/// OTP runs resource destructors as scheduler auxiliary work with a fresh
/// no-process NIF environment. This deliberately separate capability exposes
/// only operations that are meaningful without a caller. In particular it has
/// no self pid, timeslice budget, process table, or general [`EnvOps`] access.
///
/// This is Rustler compatibility plumbing, not a DREAM-native callback API.
#[doc(hidden)]
pub trait NifResourceCallbackEnv: NifReferenceMint + NifExternalTermDecoder {
    /// Canonical local node used by callback-created resource references.
    fn local_node(&self) -> Atom;
    /// Return the VM identity that binds retained Rustler local pids.
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// Return the VM identity authority used for callback resource allocation.
    ///
    /// This full domain is deliberately separate from [`LocalPidDomain`],
    /// whose public-compatible role is membership validation only. The Rustler
    /// shim borrows this callback-scoped capability solely while constructing
    /// an exact-generation resource allocation capability.
    #[doc(hidden)]
    fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain;
    /// Admit one UTF-8 atom name into this VM.
    fn intern_atom(&mut self, name: &str) -> Result<Term, Exception>;
    /// Admit one Latin-1 atom name into this VM.
    fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<Atom, Exception>;
    /// Look up a Latin-1 atom without admitting it.
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;
    /// Normalize a pid owned by this VM and reject a foreign or remote pid.
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// Observe whether a local process is alive.
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// Resolve a process-only local registered name.
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;
    /// Deliver with OTP's no-process destructor-send semantics.
    ///
    /// A successful send uses an undefined sender and sequence token and does
    /// not emit a sender trace event.
    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool;

    /// Deliver one immutable selected callback document with no sender or
    /// sequence token.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn nif_send_selected(
        &mut self,
        target: &Pid,
        msg: std::sync::Arc<NifCallTermDocument>,
    ) -> bool {
        let _ = (target, msg);
        false
    }
}

/// Hooks process-aware and higher-order native code invokes on per-process
/// state.
pub trait BifProcess {
    /// The concrete per-call process context an implementor threads into
    /// `apply_fun`. The interpreter sets this to its `ProcessBifCtx<'a>`, a
    /// context that borrows from the calling scheduler slot; this trait names
    /// it only through the associated type, so it never has to spell the
    /// concrete type or erase it through a raw pointer.
    ///
    /// The lifetime parameter lets the context borrow from the calling
    /// scheduler slot. Higher-order BIF crates forward
    /// `Option<&mut Self::Ctx<'_>>` down to `apply_fun` without naming or
    /// inspecting it.
    type Ctx<'a>;

    /// Record the exception raised by the BIF body. The dispatch
    /// loop checks `is_non_value(result)` after each BIF call and
    /// consumes this exception.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, exc: Exception);

    /// Decrement the reduction counter by a caller-supplied cost.
    fn charge_reductions(&mut self, cost: u32);

    /// Invoke a fun term synchronously in the legacy owning-term runtime.
    ///
    /// Lets higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS match-spec
    /// body funs) dispatch user-supplied fun values without depending on the
    /// interpreter crate.
    ///
    /// `fun_term` must be a fun value, a `Term` whose `Repr` is one of the
    /// fun-shaped variants (export-fun, lambda, etc.). Calling a non-fun
    /// value raises `error:{badfun, Term}`, matching `erlang:apply/2`.
    ///
    /// `ctx` is the per-call process context threaded down from the calling
    /// higher-order BIF. When `Some`, the fun body executes via a recursive
    /// dispatch loop entry that carries the same context, so funs called
    /// from inside `lists:foreach/2`, `ets:foldl/3`, and the like can reach
    /// `spawn`, `send`, `monitor`, ETS, and other process-aware BIFs. When
    /// `None`, the fun body runs without process-BIF access; this path is
    /// reserved for unit tests and the rare higher-order BIF invoked outside
    /// a scheduler slot.
    ///
    /// # Errors
    ///
    /// Returns `error:{badfun, Term}` when `fun_term` is not a fun value,
    /// and `error:{badarity, {Fun, Args}}` when it is a fun but `args` does
    /// not match its arity. The interpreter's implementation also returns
    /// `error:system_limit` when a chain of nested `apply_fun` re-entries
    /// (unresolved external-fun fallbacks calling back into `apply_fun`)
    /// would exhaust the native call stack; this guard is implementation-
    /// specific, not part of the trait's minimal contract.
    /// Selected production has no caller for this owning-term compatibility
    /// seam. [`Env::apply`] fails closed there, and generated inline imports
    /// are not compiled for that runtime.
    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception> {
        Err(Exception::system_limit_no_interner())
    }

    /// Return true when the last synchronous callback call used this context to
    /// request that the owning process stop at the callback site.
    ///
    /// The default is false for unit-test stubs and non-interpreter hosts.
    /// The interpreter uses this for `erlang:halt` invoked from native
    /// higher-order BIFs: the callback result is only an internal placeholder,
    /// so the native loop must stop before scrutinising it or invoking another
    /// callback.
    fn apply_fun_requested_halt(&self, _ctx: Option<&Self::Ctx<'_>>) -> bool {
        false
    }

    // -- NIF-1 privileged verbs -------------------------------------------
    //
    // The cross-process effects a native BIF reaches through [`Env`]. They are
    // trait methods (not [`Env`] methods) because at layer 5 `Self::Ctx<'_>` is
    // OPAQUE -- only the interpreter, which sets `Ctx = ProcessBifCtx`, can name
    // its scoped resident callbacks and drive the verb. `Env` is a thin generic forwarder
    // over `(&mut Proc, &mut Proc::Ctx, caller_pid)`; each verb here takes the
    // `ctx` (the cross-process tier) and uses the implementor's own identity as
    // the caller. Every verb has a default so the ~10 non-interpreter
    // `BifProcess` stubs (test mocks, macro compile-pass fixtures) keep
    // compiling untouched; `ProcessImpl<P>` overrides them with the real
    // resident-operation routing.

    /// The executing process's own pid. `Env::self_pid` reads the caller pid it
    /// was constructed with rather than this method, so the default here is
    /// never reached through `Env`.
    ///
    /// # Panics
    ///
    /// The default panics: a stub has no identity to report.
    fn self_pid(&self) -> Pid {
        unimplemented!("BifProcess::self_pid has no identity on a stub process")
    }

    /// The executing process's group leader. A process without an explicitly
    /// assigned leader uses its own pid, matching `erlang:group_leader/0`.
    /// Stub processes inherit that fallback through [`Self::self_pid`].
    fn group_leader(&mut self, _ctx: &mut Self::Ctx<'_>) -> Pid {
        self.self_pid()
    }

    /// Whether the process has exhausted its reduction budget and should yield
    /// after this BIF. The real runtime answers from its scheduling policy over
    /// the live reduction counter; stubs never yield.
    fn should_yield(&self) -> bool {
        false
    }

    /// Mint a fresh reference in the current VM's reference space.
    ///
    /// The interpreter obtains the canonical VM node from the live process
    /// table and draws from the node-wide counter shared by every reference
    /// source. The default is deliberately not benign: a stub has no
    /// reference allocator and must not fabricate an identity.
    ///
    /// # Panics
    ///
    /// The default panics on a stub that has no VM reference allocator.
    fn make_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> Ref {
        unimplemented!("BifProcess::make_ref has no VM reference allocator on a stub process")
    }

    /// Mint a fresh magic-marked reference in the current VM.
    ///
    /// This narrow hook is for VM-owned opaque compiled objects whose public
    /// BEAM identity is a reference. Native application code should use
    /// [`Self::make_ref`] unless it owns such a runtime object.
    #[doc(hidden)]
    fn make_magic_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> Ref {
        unimplemented!("BifProcess::make_magic_ref has no VM reference allocator on a stub process")
    }

    /// Decode one external term through this VM's atom and active-code state.
    ///
    /// Stubs have no VM state and return `None`; the interpreter supplies the
    /// exact Rustler/ERTS NIF decoder for live normal calls.
    ///
    /// Rustler compatibility seam. DREAM-native BIFs should use typed
    /// `dreamvm-nif` arguments. Runtime code that owns ETF bytes should use the
    /// option-aware decoders in `dreamvm-etf`; BEAM code should use
    /// `erlang:binary_to_term/1,2`.
    #[doc(hidden)]
    fn decode_nif_external_term(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Term, usize)> {
        None
    }

    /// Return the opaque identity of the VM that owns local pids in this call.
    ///
    /// A stub cannot fabricate this identity: retained `LocalPid` values use
    /// it to reject cross-VM encoding and delivery.
    ///
    /// Rustler compatibility seam. DREAM-native code should carry canonical
    /// [`Pid`] values and use [`EnvOps::send`] or a native process handle.
    ///
    /// # Panics
    ///
    /// The default panics on a stub that has no VM identity.
    #[doc(hidden)]
    fn local_pid_domain(&mut self, _ctx: &mut Self::Ctx<'_>) -> LocalPidDomain {
        unimplemented!("BifProcess::local_pid_domain has no VM identity on a stub process")
    }

    /// Rustler's normal-call `enif_send(env, pid, NULL, message)` operation.
    ///
    /// Unlike BEAM `!`, this accepts only a concrete local pid and reports
    /// whether delivery actually won the target-exit race. It also rejects an
    /// exiting caller and carries the `am_undefined` sequence token used by
    /// ERTS's null-message-environment branch. Default false for stubs.
    ///
    /// Rustler compatibility seam. DREAM-native BIFs should use [`Env::send`]
    /// for BEAM `!` semantics or an explicit native process handle for host
    /// messaging.
    #[doc(hidden)]
    fn nif_send(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid, _msg: Term) -> bool {
        false
    }

    /// BEAM `!`: deliver `msg` to `to`. A structurally invalid target is
    /// `error:badarg`; sending to a dead pid succeeds silently (BEAM has no
    /// liveness error on send). Default no-op-ok for stubs.
    ///
    /// # Errors
    ///
    /// The default never errors: a stub process has no target to validate,
    /// so every call returns `Ok(())`. A real implementation (see
    /// [`Env::send`]) returns `error:badarg` when `to` is structurally
    /// invalid.
    fn send(&mut self, _ctx: &mut Self::Ctx<'_>, _to: &Term, _msg: Term) -> Result<(), Exception> {
        Ok(())
    }

    /// Link the executing process to `target` (bidirectional). Returns whether a
    /// link was established (`false` if the target is gone). Default `false`.
    fn link(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> bool {
        false
    }

    /// Remove the link to `target`. Returns whether a link existed. Default
    /// `false`.
    fn unlink(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> bool {
        false
    }

    /// Monitor `target`, minting a fresh monitor reference. Returns the minted
    /// `Ref`, or `None` if the target cannot be monitored. The implementation
    /// owns the two-pid monitor table internally; the verb never exposes a
    /// `&mut` process handle. Default `None`.
    fn monitor(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> Option<Ref> {
        None
    }

    /// Monitor a remote registered name `{Name, Node}` (BEAM
    /// `monitor(process, {Name, Node})` across nodes), minting and returning
    /// the correlation `Ref`. The `{'DOWN', Ref, process, {Name, Node},
    /// Reason}` message folds into this process's mailbox on the remote
    /// target's exit (or `noconnection`), exactly as a BEAM monitor's does.
    ///
    /// `target` is the `{Name, Node}` tuple; a non-tuple, or a `{Name, Node}`
    /// whose node is the local node, is `error:badarg` (use [`Self::monitor`]
    /// for a local pid). The default is `error:badarg` for stubs with no
    /// scheduler context.
    ///
    /// # Errors
    ///
    /// The default unconditionally returns `error:badarg`: a stub has no
    /// scheduler context to arm the remote monitor against. A real
    /// implementation (see [`Env::monitor_name`]) narrows this to the
    /// `target` shape and node checks described above.
    fn monitor_name(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Term) -> Result<Ref, Exception> {
        Err(Exception::badarg_no_interner())
    }

    /// Drop the monitor identified by `mref` on `target`. When `flush` is set,
    /// any already-queued `DOWN` for it is removed from the mailbox. Returns
    /// whether a live monitor was removed. Default `false`.
    fn demonitor(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _target: &Pid,
        _mref: &Ref,
        _flush: bool,
    ) -> bool {
        false
    }

    /// Send an exit signal to `target` with `reason` (BEAM `exit/2`). Default
    /// no-op.
    fn send_exit(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid, _reason: Term) {}

    /// Arm a one-shot timer owned by the executing process, firing `delay_ms`
    /// milliseconds from now and delivering `msg` to `dest` as an ordinary
    /// message. `dest` is a local pid or a locally registered name (an atom,
    /// resolved to a live process at fire time); a remote pid or any other
    /// term is `error:badarg`. When `wrapped` is `true` the delivered term is
    /// `{timeout, Ref, Msg}` (the `erlang:start_timer/3` shape); when `false`
    /// it is the bare `Msg` (`erlang:send_after/3`). The message is detached
    /// off-heap at arm so it outlives the caller's GC. Returns the freshly
    /// minted timer `Ref`.
    ///
    /// Backs [`Env::start_timer`] and [`Env::send_after`]. A fired timer is
    /// an ordinary message; there is no new delivery path. The default
    /// (`error:badarg`) covers stubs with no timer engine.
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `dest` is not a local pid or local name,
    /// or when no timer engine is available (the default).
    fn arm_timer(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _dest: &Term,
        _delay_ms: u64,
        _msg: Term,
        _wrapped: bool,
    ) -> Result<Ref, Exception> {
        Err(Exception::badarg_no_interner())
    }

    /// Cancel (`cancel = true`) or read (`cancel = false`) the timer
    /// `timer_ref` armed by [`Self::arm_timer`], returning the milliseconds
    /// remaining until it fires, or `None` if it already fired, was cancelled,
    /// or is not a live timer of this scheduler. Reading is non-destructive;
    /// cancelling removes it.
    ///
    /// Backs [`Env::cancel_timer`] and [`Env::read_timer`]. Synchronous and
    /// local to the arming scheduler; cross-scheduler routing and wire
    /// round-trips stay above this seam on the BIF path
    /// (`erlang:cancel_timer/2`). Default `None` (no timer engine).
    fn access_timer(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _timer_ref: &Ref,
        _cancel: bool,
    ) -> Option<u64> {
        None
    }

    /// Read the node-global `persistent_term` value under `key`, copied into
    /// the caller's arena, or `None` if the key is absent. Backs
    /// [`Env::persistent_term_get`]. Default `None`: a stub or off-slot
    /// context has no `persistent_term` table.
    fn persistent_term_get(&mut self, _ctx: &mut Self::Ctx<'_>, _key: &Term) -> Option<Term> {
        None
    }

    /// Read one value from OTP's live application environment.
    ///
    /// The application controller stores these values in `ac_tab`. Implementors
    /// must read through on every call so a later `application:set_env/3,4` is
    /// immediately visible. The names are static because native accessors are
    /// declared at compile time; decoded input must not become atoms here.
    ///
    /// # Errors
    ///
    /// The default never errors: a stub has no `ac_tab` to read, so every
    /// call returns `Ok(None)`. A real implementation (see
    /// [`Env::application_env`]) returns `Err(AppEnvLookupError)` when the
    /// underlying `ac_tab` read fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn application_env(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _app: &'static str,
        _key: &'static str,
    ) -> Result<Option<Term>, AppEnvLookupError> {
        Ok(None)
    }

    /// Construct a dynamic atom term through the executing VM's atom policy.
    ///
    /// The default keeps lightweight test processes usable and enforces the
    /// canonical name limit. A real runtime overrides this method with its
    /// VM-owned atom table, including VM and process capacity checks.
    ///
    /// # Errors
    ///
    /// Returns `error:system_limit` when `name.parse::<Atom>()` rejects
    /// `name` (for example, a name longer than the 255-codepoint atom-name
    /// limit).
    fn intern_atom(&mut self, _ctx: &mut Self::Ctx<'_>, name: &str) -> Result<Term, Exception> {
        name.parse::<Atom>()
            .map(Term::atom)
            .map_err(|_| Exception::system_limit_no_interner())
    }

    /// Intern a Latin-1 atom through the executing VM's atom policy.
    ///
    /// This is the byte-oriented counterpart to [`Self::intern_atom`]. A real
    /// runtime overrides it so the resulting identity is admitted by the
    /// VM-owned atom table. The fallback preserves Latin-1 decoding and the
    /// 255-codepoint atom-name limit for lightweight test processes.
    ///
    /// # Errors
    ///
    /// Returns `error:system_limit` when `Atom::from_latin1(bytes)` rejects
    /// `bytes` (for example, a name longer than the 255-codepoint atom-name
    /// limit).
    fn intern_atom_latin1(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        bytes: &[u8],
    ) -> Result<Atom, Exception> {
        Atom::from_latin1(bytes).map_err(|_| Exception::system_limit_no_interner())
    }

    /// Look up a Latin-1 atom without inserting it.
    ///
    /// The default has no atom table and therefore reports no existing atom.
    fn existing_atom_latin1(&mut self, _ctx: &mut Self::Ctx<'_>, _bytes: &[u8]) -> Option<Atom> {
        None
    }

    /// Normalize `pid` when it belongs to this VM, or reject a remote pid.
    ///
    /// Local ownership is runtime state: a stub cannot infer it from the pid's
    /// shape and therefore rejects every value by default.
    fn canonical_local_pid(&mut self, _ctx: &mut Self::Ctx<'_>, _pid: &Pid) -> Option<Pid> {
        None
    }

    /// Whether `pid` is a live local process as observed by the caller.
    fn is_process_alive(&mut self, _ctx: &mut Self::Ctx<'_>, _pid: &Pid) -> bool {
        false
    }

    /// Register `name` for `pid` in the node-global name registry. Backs
    /// [`Env::register`]. Default `Ok(())` for stubs with no registry. The real
    /// implementation enforces the `undefined`-reserved, name-taken,
    /// already-named, and not-alive guards that OTP's `erts_register_name`
    /// applies.
    ///
    /// # Errors
    ///
    /// The default never errors: a stub has no registry to reject the
    /// registration, so every call returns `Ok(())`. A real implementation
    /// (see [`Env::register`]) returns the typed [`crate::RegisterError`]
    /// cause for the `undefined`-reserved, atom-limit, name-taken,
    /// already-registered, and not-alive guards.
    fn register_name(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _name: &Atom,
        _pid: &Pid,
    ) -> Result<(), crate::RegisterError> {
        Ok(())
    }

    /// Resolve `name` to its registered pid, or `None`. Backs [`Env::whereis`].
    /// Default `None`. A name bound to a port reports `None`: this native
    /// registry surface addresses processes.
    fn whereis_name(&mut self, _ctx: &mut Self::Ctx<'_>, _name: &Atom) -> Option<Pid> {
        None
    }

    /// Remove `name` from the registry, returning whether it was present. Backs
    /// [`Env::unregister`]. Default `false`.
    fn unregister_name(&mut self, _ctx: &mut Self::Ctx<'_>, _name: &Atom) -> bool {
        false
    }

    /// Set the executing process's `trap_exit` flag, returning its previous
    /// value. Backs [`Env::set_trap_exit`]. Default `false`.
    fn set_trap_exit(&mut self, _ctx: &mut Self::Ctx<'_>, _on: bool) -> bool {
        false
    }

    /// Set the executing process's scheduler `priority`, returning its previous
    /// value. Backs [`Env::set_priority`]. Default [`Priority::Normal`].
    fn set_priority(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _priority: crate::Priority,
    ) -> crate::Priority {
        crate::Priority::Normal
    }

    /// Arm node-topology delivery for the executing process and return the
    /// current connected-node snapshot. Backs [`Env::monitor_nodes`]. Default:
    /// empty (no scheduler context).
    ///
    /// Subscribe-then-snapshot: a node that comes up during the call may
    /// appear in both the returned snapshot and a delivered `nodeup` (a
    /// harmless duplicate), but none is ever missed.
    fn monitor_nodes(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<NodeName> {
        Vec::new()
    }

    /// Trap an OS signal for the executing process. Backs [`Env::trap_signal`].
    /// Default: no-op (no scheduler context).
    ///
    /// Arming sets the [`KernelMask::SIGNALS`] bit and records the process as
    /// a subscriber of `sig`, requesting the scheduler arm the signal's
    /// watcher (the same producer `os:set_signal` uses). Delivered signals
    /// then arrive as a signal delivery.
    fn trap_signal(&mut self, _ctx: &mut Self::Ctx<'_>, _sig: crate::Sig) {}

    // --- typed introspection reads (E3, on-scheduler twin) ----------------
    //
    // Direct reads of the BEAM side from an on-scheduler `Env` -- no eval hop,
    // no round-trip (the executing process IS on the scheduler thread, so it
    // reads authoritative resident state). The off-VM twin of each rides the
    // ADR-0015 `SubstrateQuery` channel instead (a stated round-trip). Defaults
    // are empty (no scheduler context); `ProcessImpl<P>` reads `ResidentOps`.

    /// The node-global registered names (`erlang:registered/0`). Backs
    /// [`Env::registered`]. Default empty.
    fn registered(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<Atom> {
        Vec::new()
    }

    /// Native child types installed for this VM.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn native_types(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<String> {
        Vec::new()
    }

    /// Issue one native child spawn from the exact executing resident.
    ///
    /// # Errors
    ///
    /// The default reports [`crate::NativeSpawnError::NotSupported`]. A
    /// runtime implementation returns its exact pre-issuance spawn error.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn request_native_spawn(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _ty: &str,
        _init_args: OffHeapTerm,
        _name: Option<Atom>,
    ) -> Result<crate::NativeSpawnFuture, crate::NativeSpawnError> {
        Err(crate::NativeSpawnError::NotSupported)
    }

    /// The currently connected nodes (`erlang:nodes/0`). Backs [`Env::nodes`].
    /// Unlike [`Self::monitor_nodes`] this is a pure read: it arms no topology
    /// subscription. Default empty.
    fn nodes(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<NodeName> {
        Vec::new()
    }

    /// A typed `process_info`-shaped summary of `pid`, or `None` if it is not
    /// live. Backs [`Env::process_summary`]. Default `None`.
    fn process_summary(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _pid: &Pid,
    ) -> Option<crate::ProcessSummary> {
        None
    }

    /// The node-wide process-tier memory aggregates (`erlang:memory()`-shaped).
    /// Backs [`Env::memory`]. Default zeroed.
    fn memory(&mut self, _ctx: &mut Self::Ctx<'_>) -> crate::MemoryStats {
        crate::MemoryStats {
            process_count: 0,
            total_heap_words: 0,
            total_message_queue_len: 0,
        }
    }

    // NOTE: `spawn` is intentionally NOT a verb here. Native-process spawn
    // semantics (MFA vs native closure, the run-queue-fairness question) are
    // owned by the NativeProcess process-tier chunk (substrate change #3 in
    // `docs/perf/experiments/nif-abi.md`), which has no NIF-1 consumer and no
    // settled shape. Adding a spawn verb now would be a costume; it lands with
    // its forcing consumer.

    /// Set up a closure for asynchronous trap-and-resume dispatch.
    ///
    /// Called by higher-order BIF bodies that want to park the current process
    /// and resume after the closure runs, instead of running the closure
    /// synchronously via [`Self::apply_fun`].
    ///
    /// When `Ok(Some(execution))` is returned, the implementation has described
    /// how the callback enters a later scheduler slot. Callable bytecode and
    /// native executions have staged their arguments and dispatch state. A
    /// default-runtime external-autoload execution is deliberately unentered:
    /// it roots the original fun and ordered arguments but installs no
    /// sentinel, callee owner, or instruction pointer until slot-entry
    /// re-resolution finds a callable owner or the exact flight terminal.
    ///
    /// `Ok(None)` asks the BIF body to use synchronous [`Self::apply_fun`].
    /// The real interpreter uses that result for unresolved targets only when
    /// no scheduler context can own their asynchronous continuation; every
    /// resolved static native entry is staged. The default implementation
    /// returns `Ok(None)` for non-interpreter test doubles.
    ///
    /// # Errors
    ///
    /// Returns `Err` if `fun_term` is invalid (`badarity` or `badfun`).
    ///
    /// A real interpreter stages bytecode closures and every resolved static
    /// native external fun (`fun M:F/A`). Staged native targets enter through
    /// the ordinary scheduler dispatcher, so traps, yields, mailbox awaits,
    /// and nested higher-order calls retain their normal process semantics.
    fn setup_closure_entry(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Option<dreamvm_error::ApplyFunExecution>, Exception> {
        // Default: not a real interpreter; fall back to apply_fun.
        Ok(None)
    }
}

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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // MockProcess: minimal BifProcess impl for trait-contract testing.
    //
    // Records the fun_term and args from the last apply_fun call so the
    // test can assert the method was reached with the correct values.
    // -----------------------------------------------------------------------

    struct MockProcess {
        apply_fun_called: bool,
        last_fun_term: Option<Term>,
        last_args: Vec<Term>,
        exception: Option<Exception>,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        application_env: Option<Term>,
    }

    impl MockProcess {
        fn new() -> Self {
            Self {
                apply_fun_called: false,
                last_fun_term: None,
                last_args: Vec::new(),
                exception: None,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                application_env: None,
            }
        }
    }

    impl BifProcess for MockProcess {
        type Ctx<'a> = ();

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn set_exception(&mut self, exc: Exception) {
            self.exception = Some(exc);
        }

        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            self.apply_fun_called = true;
            self.last_fun_term = Some(fun_term.clone());
            self.last_args = args.to_vec();
            // Mock returns the first arg as the result, or Nil if empty.
            Ok(args.first().cloned().unwrap_or(Term::nil()))
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn application_env(
            &mut self,
            _ctx: &mut (),
            _app: &'static str,
            _key: &'static str,
        ) -> Result<Option<Term>, AppEnvLookupError> {
            Ok(self.application_env.clone())
        }
    }

    /// Trait-contract test: verify apply_fun is dispatched through the trait
    /// surface and the mock receives the exact fun_term and args passed in.
    ///
    /// Does not test the interpreter implementation; that lives in
    /// dreamvm-interp. This test confirms the trait surface is callable and
    /// the method receives the arguments intact.
    #[test]
    fn apply_fun_trait_surface_dispatches_to_impl() {
        let mut mock = MockProcess::new();
        let fun_term = Term::int(1);
        let arg = Term::int(2);
        let result = mock.apply_fun(&fun_term, std::slice::from_ref(&arg), None);
        assert!(
            mock.apply_fun_called,
            "apply_fun must be called through the BifProcess trait"
        );
        assert_eq!(
            mock.last_fun_term.as_ref(),
            Some(&fun_term),
            "fun_term must be passed through unchanged"
        );
        assert_eq!(
            mock.last_args,
            vec![arg.clone()],
            "args must be passed through unchanged"
        );
        assert_eq!(
            result.unwrap(),
            arg,
            "mock returns first arg; result must match"
        );
    }

    /// Omitting the internal marker must name the context DREAM actually
    /// constructs, not the reserved suspendable scaffold.
    #[test]
    fn env_defaults_to_the_bif_context() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let self_pid = domain.mint_pid(0, 0).expect("valid local test pid");
        let env: Env<'_, '_, MockProcess> = Env::new_bif(&mut mock, &mut ctx, self_pid);
        let _bif_env: BifEnv<'_, '_, MockProcess> = env;
    }

    /// The `Env` timer verbs forward to the `BifProcess` operations. Against a
    /// stub with no timer engine they hit the trait defaults: arming rejects
    /// with `badarg` and access reads nothing. This confirms the verb surface
    /// routes through the trait; the real wheel wiring is tested in
    /// `dreamvm-process`.
    #[test]
    fn env_timer_verbs_forward_to_the_bif_process_ops() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let self_pid = domain.mint_pid(0, 0).expect("valid local test pid");
        let mut env = Env::new_bif(&mut mock, &mut ctx, self_pid);

        let dest = Term::int(0);
        assert!(
            env.start_timer(&dest, 100, Term::int(1)).is_err(),
            "the stub default rejects arming (no timer engine)"
        );
        assert!(
            env.send_after(&dest, 100, Term::int(1)).is_err(),
            "send_after routes through the same defaulted arm op"
        );

        let r = domain.mint_ref([1, 0, 0]).expect("valid local test ref");
        assert_eq!(
            env.cancel_timer(&r),
            None,
            "the stub default cancels nothing"
        );
        assert_eq!(env.read_timer(&r), None, "the stub default reads nothing");
    }

    /// The `Env` coverage-wrap verbs (persistent_term read, name registry,
    /// runtime process flags) forward from `Env` to the `BifProcess`
    /// operations. Against a stub with no store, registry, or process state
    /// they hit the trait defaults; this confirms the verb surface routes
    /// through the trait. The real machinery routing is exercised in
    /// `dreamvm-interp`.
    #[test]
    fn env_coverage_wrap_verbs_forward_to_the_bif_process_ops() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let self_pid = domain.mint_pid(0, 0).expect("valid local test pid");
        let mut env = Env::new_bif(&mut mock, &mut ctx, self_pid);

        // persistent_term read: the stub has no table -> None.
        assert_eq!(
            env.persistent_term_get(&Term::atom(Atom::from_utf8(b"missing").unwrap())),
            None,
            "the stub default reads no persistent_term"
        );

        // Name registry: register defaults Ok, whereis None, unregister false.
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = domain.mint_pid(7, 0).expect("valid local registered pid");
        assert_eq!(
            env.register(&name, &pid),
            Ok(()),
            "the stub default accepts registration"
        );
        assert_eq!(
            env.whereis(&name),
            None,
            "the stub default resolves nothing"
        );
        assert!(
            !env.unregister(&name),
            "the stub default removes nothing (reports false)"
        );

        // Process flags: both return the stub's prior default.
        assert!(
            !env.set_trap_exit(true),
            "the stub default reports prior trap_exit = false"
        );
        assert_eq!(
            env.set_priority(Priority::High),
            Priority::Normal,
            "the stub default reports prior priority = normal"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn env_ops_reads_application_environment_through_the_call_context() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut mock = MockProcess::new();
        mock.application_env = Some(Term::int(12));
        let mut ctx = ();
        let self_pid = domain.mint_pid(0, 0).expect("valid local test pid");
        let mut env = Env::new_bif(&mut mock, &mut ctx, self_pid);
        let ops: &mut dyn EnvOps = &mut env;

        assert!(matches!(
            ops.application_env("sample_app", "pool_size"),
            Ok(Some(value)) if value == Term::int(12)
        ));
    }
}
