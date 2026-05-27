//! `dreamvm-interp`: DREAM bytecode interpreter.
//!
//! Drives the DREAM IR end-to-end: one synchronous dispatch loop, one process,
//! no scheduler. v0.1 target: `factorial(20)` returns `Term::Int(2432902008176640000)`.
//!
//! v0.2 substrate: [`ProcessImpl`] and [`Dispatcher`] are now generic over
//! [`SchedulingPolicy`]. The concrete [`LatencyPolicy`] implementation produces
//! identical codegen to the v0.1 hand-written single-policy version (zero vtable,
//! all consts folded). The public [`Process`] type alias preserves the v0.1 surface.
//!
//! See `docs/crates/dreamvm-interp.md` for scope and design rationale.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_error::Exception;
use dreamvm_ir::{DreamModule, Instruction, Label, Operand, Register};
use dreamvm_process::{ProcessTable, Signal, SignalDispatch};
use dreamvm_term::{AtomIndex, Pid, Repr, Term};
use thiserror::Error;

// ---------------------------------------------------------------------------
// ProcessBifCtx
// ---------------------------------------------------------------------------

/// A pending spawn request recorded by `bif_spawn_3`.
///
/// The scheduler drains this list after each slot and creates a `Task<P>` for
/// each pending spawn. Carrying the spawn intent here avoids a layer violation
/// (the `EntryPoint` type lives in `dreamvm-sched`, which is above this crate).
///
/// Fields: (child_pid, function_atom, args_vec).
pub type SpawnRequest = (
    dreamvm_term::Pid,
    dreamvm_term::AtomIndex,
    Vec<dreamvm_term::Term>,
);

/// Context required by process-aware BIFs (spawn/send/self).
///
/// Carries a mutable reference to the `ProcessTable` and the calling
/// process's `Pid`. Passed into `dispatch_loop` as `Option<&mut ProcessBifCtx>`
/// so callers that do not need process BIFs (e.g. unit tests, `call_function`)
/// can pass `None` and pay no overhead.
///
/// ## v0.2 design note
///
/// At v0.2, process BIFs are hand-written (not `#[bif]`-decorated) because
/// the `#[bif]` macro cannot yet thread process-table access through the BIF
/// body. The `#[bif(wants_process = true)]` extension is documented as an
/// open question for v0.3.
///
/// At v0.3+ the scheduler will use a single-threaded `RefCell<ProcessTable>`
/// or an `Arc<Mutex<ProcessTable>>`; for v0.2 the `&mut ProcessTable`
/// reference is held exclusively on the scheduler thread, so no lock is needed.
pub struct ProcessBifCtx<'a> {
    /// The `ProcessTable` for the current scheduler.
    pub table: &'a mut ProcessTable,
    /// Table of process-aware BIF bodies.
    pub process_bif_table: &'a ProcessBifTable,
    /// Atom table shared between the scheduler and the process table.
    ///
    /// Required by the signal drain loop to construct EXIT and DOWN message
    /// terms (`{'EXIT', From, Reason}` and `{'DOWN', Ref, process, Pid,
    /// Reason}`). Carried here rather than as a separate parameter so the
    /// `dispatch_loop` signature stays stable.
    pub atom_table: &'a AtomTable,
    /// Pending spawn requests from `bif_spawn_3`.
    ///
    /// The scheduler drains this after each `run_one` slot, creating a
    /// `Task<P>` for each entry so the spawned process actually executes.
    pub spawn_requests: Vec<SpawnRequest>,
    /// PIDs of processes that were sent a message this slot.
    ///
    /// The scheduler drains this after each `run_one` slot and calls
    /// `pool.wake(pid)` for each entry whose process is in `Waiting` state
    /// (i.e. was parked in a receive). This decouples send semantics (which
    /// only touches `ProcessTable`) from pool scheduling (which lives in
    /// `dreamvm-sched`).
    pub wakeups: Vec<erly_symbols::Pid>,
    /// PIDs of processes whose signal queues received a new signal this slot.
    ///
    /// Signal arrival should wake a `Waiting` process just as message arrival
    /// does: a process parked on `receive` must be rescheduled when an exit
    /// signal or DOWN arrives, even if no message matches. The scheduler drains
    /// this list after each `run_one` slot and calls `pool.wake(pid)` for each
    /// entry whose process is in `Waiting` state.
    ///
    /// OTP: a Waiting process is transitioned `Waiting -> Runnable` by
    /// `erts_proc_notify_new_sig` when a non-message signal is enqueued in the
    /// outer queue (`erl_proc_sig_queue.c` signal-enqueue functions call
    /// `erts_proc_notify_new_sig` after inserting into the outer queue).
    pub signal_wakeups: Vec<erly_symbols::Pid>,
}

// ---------------------------------------------------------------------------
// SchedulingPolicy trait family
//
// Zero-cost abstraction over per-pool scheduler knobs. The dispatcher and
// process are generic over `P: SchedulingPolicy`; each pool instantiates its
// own monomorphized copy. All constants are compile-time; no vtable, no runtime
// branching on policy. Codegen on the default `LatencyPolicy` path is identical
// to the v0.1 hand-written single-policy version.
//
// Sub-trait definitions live here for v0.2 substrate; the full GcStrategy and
// pool-coordinator machinery lands when dreamvm-gc and dreamvm-sched arrive.
// ---------------------------------------------------------------------------

/// Per-instruction cost model.
///
/// Const-foldable by design. Every impl should return compile-time constants
/// (or simple arithmetic on them) so the compiler can fold the reduction
/// decrement to a single immediate.
pub trait CostModel: Send + Sync + 'static {
    /// The reduction cost of executing one IR instruction.
    ///
    /// Returns a `u32`; 0 means free (cooperative/no-preempt pools can return
    /// 0 here and the compiler eliminates the decrement entirely).
    fn cost(op: &Instruction) -> u32;
}

/// When to check the reduction budget.
///
/// Compile-time specialised per pool; the check site is a simple `bool`
/// predicate on `fcalls` that the compiler inlines at every call boundary
/// (or never, for `NoYield`).
pub trait YieldStrategy: Send + Sync + 'static {
    /// Return `true` if the process should yield to the scheduler.
    ///
    /// Called after every cost decrement. The pool's `ALLOW_PREEMPTION` const
    /// guards whether this is ever called at all; when `false` the call site
    /// is dead code and the compiler removes it.
    fn should_yield(fcalls: i32) -> bool;
}

/// Placeholder GC strategy associated type.
///
/// Full `GcStrategy` trait and implementations land with `dreamvm-gc` at v0.2.
/// This marker keeps the `SchedulingPolicy` shape stable so downstream v0.2
/// crates can bind `type GcStrategy = DefaultGc` without an API change.
pub trait GcStrategy: Send + Sync + 'static {}

/// The complete per-pool scheduling policy.
///
/// Every associated constant is compile-time; every associated type is a
/// zero-sized marker or a const-only trait. The dispatcher is generic over
/// `P: SchedulingPolicy`; `Pool<P>` instantiates its own monomorphized copy.
///
/// Zero-cost discipline: NEVER add runtime state to this trait. Policy is
/// compile-time identity, not runtime data.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Per-instruction cost model. Const-foldable per pool.
    type CostModel: CostModel;

    /// Yield-check strategy. Inlined at every call boundary; dead code when
    /// `ALLOW_PREEMPTION = false`.
    type YieldStrategy: YieldStrategy;

    /// GC strategy for processes on this pool. Placeholder until `dreamvm-gc`
    /// lands; bind to [`DefaultGc`] for the standard generational collector.
    type GcStrategy: GcStrategy;

    /// Initial reduction budget per scheduler slot.
    ///
    /// `LatencyPolicy` uses 4000, matching BEAM's `CONTEXT_REDS`. Throughput
    /// pools use larger values (e.g., 40000). Cooperative pools use `i32::MAX`.
    const SLOT_BUDGET: i32;

    /// Whether the dispatcher inserts preemption checks.
    ///
    /// When `false`, all yield checks are elided by the compiler. Set to
    /// `false` for cooperative/OS-thread pools.
    const ALLOW_PREEMPTION: bool;

    /// Whether async preemption (signal-based watchdog) is active for
    /// processes on this pool.
    const ALLOW_ASYNC_PREEMPT: bool;

    /// BIF cost scaling: numerator of the `raw_cost * NUMER / DENOM` factor
    /// applied in the macro-generated BIF wrapper.
    ///
    /// - `LatencyPolicy`: 1 (identity).
    /// - `ThroughputPolicy`: 1 (yields 10x less via denominator = 10).
    /// - `CooperativePolicy`: 0 (check elided entirely).
    const COST_MULTIPLIER_NUMERATOR: u32;

    /// BIF cost scaling: denominator. Must be > 0.
    const COST_MULTIPLIER_DENOMINATOR: u32;

    /// `true` iff processes on this pool run on dedicated OS threads (1:1)
    /// rather than multiplexed (M:N).
    const USE_OS_THREADS: bool;
}

// ---------------------------------------------------------------------------
// Standard cost model: uniform cost 1 per instruction.
// ---------------------------------------------------------------------------

/// Standard uniform-cost model: every instruction costs 1 reduction.
///
/// v0.1 uses uniform cost throughout. The per-instruction cost table and
/// per-BIF annotation path land with the `#[bif]` macro at v0.2 (A3).
pub struct StandardCost;

impl CostModel for StandardCost {
    #[inline(always)]
    fn cost(_op: &Instruction) -> u32 {
        1
    }
}

// ---------------------------------------------------------------------------
// Yield strategies
// ---------------------------------------------------------------------------

/// Yield at every call boundary when `fcalls` reaches zero.
///
/// Matches BEAM's cooperative preemption model: the reduction counter is
/// checked at every function call; when it hits zero the process yields.
pub struct AtCallBoundary;

impl YieldStrategy for AtCallBoundary {
    #[inline(always)]
    fn should_yield(fcalls: i32) -> bool {
        fcalls <= 0
    }
}

/// Never yield.
///
/// Used by cooperative and OS-thread pools where yield is explicit-only.
/// The compiler sees this as a dead branch and removes the check site.
pub struct NoYield;

impl YieldStrategy for NoYield {
    #[inline(always)]
    fn should_yield(_fcalls: i32) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// GC strategy placeholders
// ---------------------------------------------------------------------------

/// Default generational copying collector.
///
/// Placeholder until `dreamvm-gc` lands at v0.2. `LatencyPolicy` binds this.
pub struct DefaultGc;
impl GcStrategy for DefaultGc {}

// ---------------------------------------------------------------------------
// LatencyPolicy: BEAM-compatible default
// ---------------------------------------------------------------------------

/// BEAM-compatible latency policy.
///
/// - Slot budget: 4000 (matches `CONTEXT_REDS` in `erl_vm.h:53`).
/// - Yield at every call boundary.
/// - Async preemption: on.
/// - BIF cost scaling: 1/1 (identity).
/// - OS threads: no (M:N green threads).
///
/// This is the default pool policy. All v0.1 code runs on this policy.
/// The monomorphized dispatcher for `LatencyPolicy` generates code identical
/// to the v0.1 hand-written single-policy version.
pub struct LatencyPolicy;

impl SchedulingPolicy for LatencyPolicy {
    type CostModel = StandardCost;
    type YieldStrategy = AtCallBoundary;
    type GcStrategy = DefaultGc;

    const SLOT_BUDGET: i32 = 4000;
    const ALLOW_PREEMPTION: bool = true;
    const ALLOW_ASYNC_PREEMPT: bool = true;
    const COST_MULTIPLIER_NUMERATOR: u32 = 1;
    const COST_MULTIPLIER_DENOMINATOR: u32 = 1;
    const USE_OS_THREADS: bool = false;
}

// ---------------------------------------------------------------------------
// InterpError
// ---------------------------------------------------------------------------

/// Errors produced by the interpreter.
#[derive(Debug, Error)]
pub enum InterpError {
    /// The instruction pointer moved out of bounds.
    #[error("instruction pointer out of range: {ip}")]
    InstructionPointerOutOfRange {
        /// The out-of-range IP value.
        ip: usize,
    },

    /// The interpreter encountered an opcode it does not implement.
    ///
    /// `name` is the opcode variant name as a static string, making it
    /// machine-readable for downstream tooling (e.g. the A1 opcode-coverage
    /// chunk). The v0.3 `String` form was not programmatically inspectable
    /// and could change between Rust versions. (Post-mortem V.)
    #[error("unsupported instruction: {name}")]
    UnsupportedInstruction {
        /// The opcode variant name.
        name: &'static str,
    },

    /// A branch or call targeted a label not present in the module.
    #[error("invalid label: {0:?}")]
    InvalidLabel(Label),

    /// A type-test or equality guard failed but no fail label was provided.
    #[error("guard failed with no branch label")]
    GuardFailedNoBranch,

    /// An unhandled exception propagated to the top of the call stack.
    #[error("uncaught exception: {0:?}")]
    Exception(dreamvm_error::Exception),

    /// A register index is out of bounds. Indicates an IR consistency bug.
    ///
    /// Per `docs/stewardship/resilience.md`: fail-fast at framework invariants.
    /// A register reference that exceeds the allocated file is a DREAM bug,
    /// not valid bytecode; returning `Err` here surfaces it immediately.
    #[error("register out of bounds: {reg:?}")]
    RegisterOutOfBounds {
        /// The out-of-range register reference.
        reg: Register,
    },

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// The atom index of the function name.
        name: AtomIndex,
        /// The expected arity.
        arity: u32,
    },

    /// The process executed a `wait` instruction with an empty mailbox.
    ///
    /// This is not an error; it is the normal path for a process blocking on
    /// a receive. The scheduler handles this by parking the process and
    /// resuming it at `resume_ip` when a message arrives.
    ///
    /// The `resume_ip` is the instruction offset of the `LoopRec` instruction
    /// that heads the receive loop (the instruction to jump to on wake-up).
    #[error("process waiting for message (resume ip: {resume_ip})")]
    WaitingForMessage {
        /// Instruction pointer to resume at when a message arrives.
        ///
        /// This is the resolved offset of the `LoopRec` label, not the `Wait`
        /// label itself. The scheduler stores this in the `Task` so the process
        /// resumes from the correct point.
        resume_ip: usize,
    },
}

// ---------------------------------------------------------------------------
// ReturnFrame
// ---------------------------------------------------------------------------

/// One entry on the call-return stack.
///
/// Pushed by [`Instruction::Call`]; popped by [`Instruction::Return`].
///
/// The `return_ip` field is `pub` so that test helpers can inspect the call
/// stack directly without needing a dedicated accessor. Callers outside tests
/// should not construct `ReturnFrame` values; the interpreter owns the stack.
#[derive(Debug, Clone)]
pub struct ReturnFrame {
    /// Instruction-pointer offset to resume at after `Return`.
    pub return_ip: usize,
}

// ---------------------------------------------------------------------------
// ProcessImpl<P> and Process alias
// ---------------------------------------------------------------------------

/// Per-process interpreter state, generic over the pool's scheduling policy.
///
/// v0.2 substrate: `ProcessImpl<P>` carries a `PhantomData<P>` so the
/// monomorphized dispatcher can specialize per policy without any runtime cost.
/// The policy type is a zero-sized marker; no policy data is stored in the
/// process.
///
/// For the v0.1 public surface, use the [`Process`] type alias instead.
pub struct ProcessImpl<P: SchedulingPolicy> {
    /// X-register file.
    ///
    /// Fixed 1024-slot allocation matching BEAM's register count. See
    /// `docs/crates/dreamvm-interp.md`.
    pub x_regs: Vec<Term>,
    /// Y-register stack (stack-frame locals; Allocate pushes, Deallocate pops).
    pub y_stack: Vec<Term>,
    /// Call-return stack. Pushed on `Call`; popped on `Return`.
    pub call_stack: Vec<ReturnFrame>,
    /// Reduction counter.
    ///
    /// Decremented by `P::CostModel::cost(op)` per instruction. When
    /// `P::ALLOW_PREEMPTION` is true and `P::YieldStrategy::should_yield`
    /// returns true, the dispatcher will yield (v0.2+ with scheduler). At
    /// v0.1 there is no scheduler; the counter is present so v0.2 can wire
    /// the yield path without changing the `ProcessImpl` layout. Initial value
    /// is `P::SLOT_BUDGET`.
    pub fcalls: i32,
    /// Instruction pointer: offset into `DreamModule::instructions`.
    pub ip: usize,
    /// Process identity.
    pub pid: Pid,
    /// Pending exception set by `#[bif]`-generated wrappers (or by
    /// `set_exception`) when a BIF returns `Err(exc)` or panics.
    ///
    /// `None` at process creation and after the exception is consumed.
    /// The dispatch loop must check this field after every BIF call
    /// site that goes through a `#[bif]` wrapper and propagate the
    /// exception when set (B2 scheduler integration / dispatch_loop
    /// follow-on work). Direct dispatch through `BifTable::dispatch`
    /// (the v0.1 path) does not set this field; it returns
    /// `Err(Exception)` directly to the dispatch loop.
    ///
    /// ## B2 integration note
    ///
    /// Once `#[bif]`-wrapped BIFs are called via a process-local
    /// wrapper, the dispatch loop must gate on
    /// `process.exception.take()` after each wrapper call and convert
    /// it to `Err(InterpError::Exception(_))`. Until then this field
    /// is populated but never consumed by the dispatch loop.
    pub exception: Option<Exception>,
    /// Zero-sized policy marker. No runtime cost.
    _policy: std::marker::PhantomData<P>,
}

/// The default process type, using the BEAM-compatible [`LatencyPolicy`].
///
/// This alias preserves the v0.1 public surface: all existing code that
/// names `Process` continues to compile unchanged.
pub type Process = ProcessImpl<LatencyPolicy>;

/// X-register file size. 1024 slots matches BEAM's register count.
const X_REG_COUNT: usize = 1024;

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Create a new process with zeroed registers and a fresh reduction budget.
    ///
    /// The initial `fcalls` value is taken from `P::SLOT_BUDGET`, so each pool
    /// starts processes with the correct budget for its policy.
    pub fn new(pid: Pid) -> Self {
        Self {
            x_regs: (0..X_REG_COUNT).map(|_| Term(Repr::Nil)).collect(),
            y_stack: Vec::new(),
            call_stack: Vec::new(),
            fcalls: P::SLOT_BUDGET,
            ip: 0,
            pid,
            exception: None,
            _policy: std::marker::PhantomData,
        }
    }

    /// Load argument terms into `X[0..args.len()]`.
    ///
    /// Called before `run()` to place the entry-point arguments where the
    /// BEAM calling convention expects them.
    pub fn set_args(&mut self, args: &[Term]) {
        for (i, arg) in args.iter().enumerate() {
            self.x_regs[i] = arg.clone();
        }
    }

    /// Record a pending exception on this process.
    ///
    /// Called by `#[bif]`-generated wrappers when the BIF returns
    /// `Err(exc)` or panics in the `catch_unwind` branch. The wrapper
    /// returns `Term::NON_VALUE` as a sentinel; the dispatch loop is
    /// responsible for checking `process.exception.take()` after each
    /// BIF wrapper call and routing to exception handling.
    ///
    /// Direct `BifTable::dispatch` calls (the v0.1 hot path) do not
    /// use this field; they return `Err(Exception)` directly.
    ///
    /// ## B2 / dispatch_loop integration
    ///
    /// When `#[bif]`-wrapped BIFs are invoked via the process-local
    /// wrapper path, the dispatch loop must check `process.exception`
    /// after each call and propagate it:
    /// ```text
    /// let result = some_bif_bif(process, args);
    /// if result.is_non_value() {
    ///     let exc = process.exception.take()
    ///         .expect("NON_VALUE implies exception was set");
    ///     return Err(InterpError::Exception(exc));
    /// }
    /// ```
    pub fn set_exception(&mut self, exc: Exception) {
        debug_assert!(
            self.exception.is_none(),
            "BIF set_exception called with prior unhandled exception -- \
             dispatch loop forgot to consume it",
        );
        self.exception = Some(exc);
    }

    /// Decrement the reduction counter by `cost`.
    ///
    /// Called by `#[bif]`-generated wrappers after scaling the raw BIF
    /// cost by `P::COST_MULTIPLIER_NUMERATOR / P::COST_MULTIPLIER_DENOMINATOR`.
    /// Uses saturating subtraction so that `fcalls` stays within `i32` range
    /// even under extreme BIF costs; the scheduler integration detects
    /// `fcalls <= 0` via `P::YieldStrategy::should_yield`.
    pub fn charge_reductions(&mut self, cost: u32) {
        self.fcalls = self.fcalls.saturating_sub(cost as i32);
    }
}

// ---------------------------------------------------------------------------
// BifProcess impl for ProcessImpl<P>
//
// Exposes the BIF callback surface (`set_exception`, `charge_reductions`,
// `apply_fun`) via the `dreamvm-bif-traits::BifProcess` trait so that
// higher-order BIF crates (layer 6: lists, maps, ETS match-spec body funs)
// can invoke user-supplied fun values through this trait without depending on
// `dreamvm-interp` (layer 7 -> layer 6 inversion would be a cycle).
// ---------------------------------------------------------------------------

impl<P: SchedulingPolicy> dreamvm_bif_traits::BifProcess for ProcessImpl<P> {
    fn set_exception(&mut self, exc: Exception) {
        self.set_exception(exc);
    }

    fn charge_reductions(&mut self, cost: u32) {
        self.charge_reductions(cost);
    }

    /// Invoke a fun term with the given args, returning its result or the
    /// exception it raised.
    ///
    /// # Stub at v0.4 P3
    ///
    /// A1 (BEAM opcode coverage) lands `make_fun3` / `call_fun` /
    /// `call_fun2` and replaces this stub with a real call into the
    /// dispatcher. Until then, higher-order BIFs that route through
    /// `apply_fun` raise a `not_yet_implemented` exception at runtime.
    ///
    /// Non-fun arguments would raise `error:badarg` in the real
    /// implementation per BEAM `erlang:apply/2` semantics (OTP source:
    /// `erts/emulator/beam/bif.c` `apply_2`).
    fn apply_fun(&mut self, _fun_term: &Term, _args: &[Term]) -> Result<Term, Exception> {
        let atom = erly_symbols::Atom::from_utf8(b"apply_fun_not_yet_implemented")
            .expect("valid ASCII atom");
        Err(Exception::error(Term::atom(atom)))
    }
}

// ---------------------------------------------------------------------------
// Dispatcher<P>
// ---------------------------------------------------------------------------

/// The per-pool bytecode dispatcher, generic over [`SchedulingPolicy`].
///
/// At v0.2 this becomes the per-pool entry point used by `dreamvm-sched`.
/// At v0.1 it is called directly via `run` and `call_function`. The struct
/// carries no state; it exists as a named container for the generic so the
/// pool-of-dispatchers design (`Pool<P>` holds a `Dispatcher<P>`) can be
/// assembled later without an API change.
pub struct Dispatcher<P: SchedulingPolicy> {
    _policy: std::marker::PhantomData<P>,
}

impl<P: SchedulingPolicy> Dispatcher<P> {
    /// Create a new dispatcher for policy `P`.
    pub fn new() -> Self {
        Self {
            _policy: std::marker::PhantomData,
        }
    }

    /// Run `process` against `module` until it returns or raises.
    ///
    /// This is the hot path. Every policy-specific knob (`SLOT_BUDGET`,
    /// `ALLOW_PREEMPTION`, `CostModel::cost`, `YieldStrategy::should_yield`)
    /// is a compile-time constant or inline function; the compiler folds them
    /// into the generated machine code for each pool's monomorphized copy.
    ///
    /// `proc_ctx` carries the process table reference needed by
    /// process-aware BIFs (`spawn/3`, `send/2`, `self/0`). Pass `None`
    /// when process BIFs are not needed (unit tests, single-process
    /// call paths).
    pub fn run(
        &self,
        process: &mut ProcessImpl<P>,
        module: &DreamModule,
        bif_table: &dreamvm_bif_erlang::BifTable,
        proc_ctx: Option<&mut ProcessBifCtx<'_>>,
    ) -> Result<Term, InterpError> {
        dispatch_loop::<P>(process, module, bif_table, proc_ctx)
    }
}

impl<P: SchedulingPolicy> Default for Dispatcher<P> {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// run -- public convenience entry using LatencyPolicy
// ---------------------------------------------------------------------------

/// Run a process against a module until it returns normally or raises.
///
/// Uses [`LatencyPolicy`] (the BEAM-compatible default). For other policies,
/// construct a [`Dispatcher<P>`] directly.
///
/// Returns the value in `X[0]` at top-level `Return`, or an [`InterpError`]
/// if an uncaught exception propagates or an interpreter fault occurs.
///
/// `proc_ctx` carries the process table for process-aware BIFs. Pass `None`
/// when process BIFs are not needed.
pub fn run(
    process: &mut Process,
    module: &DreamModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_>>,
) -> Result<Term, InterpError> {
    dispatch_loop::<LatencyPolicy>(process, module, bif_table, proc_ctx)
}

// ---------------------------------------------------------------------------
// call_function -- convenience entry point
// ---------------------------------------------------------------------------

/// Run a function by name and arity against a loaded [`DreamModule`].
///
/// Looks up the function in `module.functions` by `(name, arity)`, sets
/// `X[0..arity]` from `args`, and runs the interpreter to completion using
/// [`LatencyPolicy`].
///
/// Returns the value in `X[0]` on normal return, or an [`InterpError`] on
/// an uncaught exception or interpreter fault.
///
/// Process-aware BIFs are not available through this path (pass `None`
/// for `proc_ctx`). Use [`Dispatcher::run`] with an explicit
/// [`ProcessBifCtx`] when process BIFs are needed.
pub fn call_function(
    module: &DreamModule,
    function: AtomIndex,
    args: &[Term],
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<Term, InterpError> {
    call_function_with_policy::<LatencyPolicy>(module, function, args, bif_table)
}

/// Run a function by name and arity using a caller-specified policy.
///
/// Policy-generic companion to [`call_function`]. Used by v0.2+ pools
/// (`dreamvm-sched`'s `Pool<P>`) to invoke functions without going through the
/// `LatencyPolicy`-fixed convenience entry.
pub fn call_function_with_policy<P: SchedulingPolicy>(
    module: &DreamModule,
    function: AtomIndex,
    args: &[Term],
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<Term, InterpError> {
    let arity = args.len() as u32;

    let func_ir = module
        .functions
        .iter()
        .find(|f| f.name == function && f.arity == arity)
        .ok_or(InterpError::FunctionNotFound {
            name: function,
            arity,
        })?;

    let entry_ip = resolve_label(module, func_ir.entry)?;

    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("static node name is a valid atom");
    let inner_pid = erly_symbols::Pid::new(node, 0, 0, 0);
    let pid = Pid::new(inner_pid);

    let mut process = ProcessImpl::<P>::new(pid);
    process.set_args(args);
    process.ip = entry_ip;

    dispatch_loop::<P>(&mut process, module, bif_table, None)
}

// ---------------------------------------------------------------------------
// dispatch_loop -- the generic hot path
// ---------------------------------------------------------------------------

/// The inner dispatch loop, monomorphized per `P: SchedulingPolicy`.
///
/// All policy-specific constants (`P::SLOT_BUDGET`, `P::ALLOW_PREEMPTION`,
/// `P::CostModel::cost`, `P::YieldStrategy::should_yield`) are compile-time
/// or inlined pure functions. The compiler sees one concrete type per
/// instantiation and generates code equivalent to a hand-written single-policy
/// loop.
///
/// `proc_ctx` carries the process table and the process-aware BIF table.
/// When `Some`, the loop checks the `ProcessBifTable` as a fallback when
/// the main `BifTable` has no match for an MFA. When `None`, an unmatched
/// external call returns `UnsupportedInstruction` (same as v0.1 behaviour).
///
/// v0.1 note: the yield path (`P::YieldStrategy::should_yield`) is present but
/// there is no scheduler to yield into. When `ALLOW_PREEMPTION = true` and the
/// budget hits zero, the counter saturates and execution continues; the
/// scheduler integration (v0.2 `dreamvm-sched`) will wire the actual yield
/// return here.
fn dispatch_loop<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    mut proc_ctx: Option<&mut ProcessBifCtx<'_>>,
) -> Result<Term, InterpError> {
    loop {
        let instr = module
            .instructions
            .get(process.ip)
            .ok_or(InterpError::InstructionPointerOutOfRange { ip: process.ip })?;

        // Reduction accounting.
        //
        // `P::CostModel::cost(instr)` is a compile-time constant for all v0.1
        // opcodes (StandardCost returns 1 unconditionally). The compiler folds
        // this to a single `sub` instruction. `saturating_sub` keeps `fcalls`
        // from wrapping below i32::MIN on very long-running programs.
        let cost = P::CostModel::cost(instr);
        process.fcalls = process.fcalls.saturating_sub(cost as i32);

        // Yield check.
        //
        // When `P::ALLOW_PREEMPTION = false` (CooperativePolicy, OsThreadPolicy)
        // the compiler sees `if false { ... }` here and removes the block
        // entirely. When true, `P::YieldStrategy::should_yield` is inlined; at
        // v0.1 there is no scheduler so we continue regardless.
        //
        // v0.2: replace this stub with the actual scheduler return.
        if P::ALLOW_PREEMPTION && P::YieldStrategy::should_yield(process.fcalls) {
            // Yield path: at v0.1 the scheduler does not exist; execution
            // continues past this point.
            // B2: when the scheduler return lands here, reset fcalls to
            // P::SLOT_BUDGET on resume; otherwise the predicate fires every
            // instruction past zero.
        }

        match instr {
            // ------------------------------------------------------------------
            // Metadata / markers -- skip.
            // ------------------------------------------------------------------
            Instruction::Label { .. } | Instruction::Line { .. } | Instruction::FuncInfo { .. } => {
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // move {src, dst}
            // ------------------------------------------------------------------
            Instruction::Move { src, dst } => {
                let v = eval_operand(src, process)?;
                store_register(*dst, v, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // return
            // ------------------------------------------------------------------
            Instruction::Return => match process.call_stack.pop() {
                Some(frame) => process.ip = frame.return_ip,
                None => return Ok(process.x_regs[0].clone()),
            },

            // ------------------------------------------------------------------
            // call {arity, label}
            // ------------------------------------------------------------------
            Instruction::Call { arity, label } => {
                process.call_stack.push(ReturnFrame {
                    return_ip: process.ip + 1,
                });
                process.ip = resolve_label(module, *label)?;
                let _ = arity;
            }

            // ------------------------------------------------------------------
            // call_only {arity, label} -- tail call; no return frame pushed.
            // ------------------------------------------------------------------
            Instruction::CallOnly { arity, label } => {
                process.ip = resolve_label(module, *label)?;
                let _ = arity;
            }

            // ------------------------------------------------------------------
            // call_ext {arity, dest} -- non-tail external call.
            //
            // At v0.1 the only supported external targets are registered BIFs.
            // At v0.2, process-aware BIFs (spawn/send/self) are checked as a
            // fallback when the main BIF table has no match.
            // Non-BIF external calls (e.g. inter-module calls to user code) are
            // unsupported and return UnsupportedInstruction.
            // ------------------------------------------------------------------
            Instruction::CallExt { arity, dest } => {
                let module_name = dest.module.atom().as_str();
                let func_name = dest.function.atom().as_str();
                let arg_count = *arity as usize;
                match bif_table.lookup(module_name, func_name, dest.arity) {
                    Some(bif_ref) => {
                        let args: Vec<Term> =
                            (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                        match bif_table.dispatch(bif_ref, &args) {
                            Ok(result) => {
                                process.x_regs[0] = result;
                                // BIF dispatch is synchronous: no call frame was
                                // pushed, so advance past the call_ext like any
                                // other expression-yielding opcode.
                                process.ip += 1;
                            }
                            Err(exc) => {
                                return Err(InterpError::Exception(exc));
                            }
                        }
                    }
                    None => {
                        // Fallback: check the process-aware BIF table.
                        if let Some(ctx) = proc_ctx.as_mut() {
                            if let Some(idx) =
                                ctx.process_bif_table
                                    .lookup(module_name, func_name, dest.arity)
                            {
                                let args: Vec<Term> =
                                    (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                                match ctx.process_bif_table.dispatch(
                                    idx,
                                    &process.pid,
                                    &args,
                                    ctx.table,
                                ) {
                                    Ok(result) => {
                                        process.x_regs[0] = result;
                                        process.ip += 1;
                                    }
                                    Err(exc) => {
                                        return Err(InterpError::Exception(exc));
                                    }
                                }
                                // Drain signal wakeups stashed by BIF shims
                                // (e.g. exit/2) into the ctx-level vec so the
                                // scheduler sees them. OTP equivalent:
                                // `erts_proc_notify_new_sig` called post-enqueue.
                                ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
                            } else {
                                return Err(InterpError::UnsupportedInstruction {
                                    name: "call_ext",
                                });
                            }
                        } else {
                            return Err(InterpError::UnsupportedInstruction { name: "call_ext" });
                        }
                    }
                }
            }

            // ------------------------------------------------------------------
            // call_ext_only {arity, dest} -- tail external call (+ call_ext_last).
            //
            // Same BIF dispatch as call_ext but without pushing a return frame
            // (tail call). At v0.2, process-aware BIFs are checked as a fallback
            // when the main BIF table has no match.
            // ------------------------------------------------------------------
            Instruction::CallExtOnly { arity, dest } => {
                let module_name = dest.module.atom().as_str();
                let func_name = dest.function.atom().as_str();
                let arg_count = *arity as usize;
                match bif_table.lookup(module_name, func_name, dest.arity) {
                    Some(bif_ref) => {
                        let args: Vec<Term> =
                            (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                        match bif_table.dispatch(bif_ref, &args) {
                            Ok(result) => {
                                process.x_regs[0] = result;
                                // Tail call: do not push a return frame; pop the
                                // current one (same as Return).
                                match process.call_stack.pop() {
                                    Some(frame) => process.ip = frame.return_ip,
                                    None => return Ok(process.x_regs[0].clone()),
                                }
                            }
                            Err(exc) => {
                                return Err(InterpError::Exception(exc));
                            }
                        }
                    }
                    None => {
                        // Fallback: check the process-aware BIF table.
                        if let Some(ctx) = proc_ctx.as_mut() {
                            if let Some(idx) =
                                ctx.process_bif_table
                                    .lookup(module_name, func_name, dest.arity)
                            {
                                let args: Vec<Term> =
                                    (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                                match ctx.process_bif_table.dispatch(
                                    idx,
                                    &process.pid,
                                    &args,
                                    ctx.table,
                                ) {
                                    Ok(result) => {
                                        process.x_regs[0] = result;
                                        // Tail: pop same as Return.
                                        match process.call_stack.pop() {
                                            Some(frame) => process.ip = frame.return_ip,
                                            None => {
                                                // Drain before returning.
                                                ctx.signal_wakeups
                                                    .extend(ctx.table.take_pending_wakeups());
                                                return Ok(process.x_regs[0].clone());
                                            }
                                        }
                                    }
                                    Err(exc) => {
                                        return Err(InterpError::Exception(exc));
                                    }
                                }
                                // Drain signal wakeups stashed by BIF shims
                                // into the ctx-level vec (tail-call path).
                                ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
                            } else {
                                return Err(InterpError::UnsupportedInstruction {
                                    name: "call_ext_only",
                                });
                            }
                        } else {
                            return Err(InterpError::UnsupportedInstruction {
                                name: "call_ext_only",
                            });
                        }
                    }
                }
            }

            // ------------------------------------------------------------------
            // allocate {stack_need, live}
            // ------------------------------------------------------------------
            Instruction::Allocate { stack_need, .. } => {
                // `live` is unused at v0.1. At v0.2 it will be wired for GC
                // root-set pruning: only X[0..live] need to be traced after
                // the allocation point. The field is carried in the IR so the
                // v0.2 GC integration can read it without an IR change.
                for _ in 0..*stack_need {
                    process.y_stack.push(Term(Repr::Nil));
                }
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // deallocate {n}
            // ------------------------------------------------------------------
            Instruction::Deallocate { n } => {
                let new_len = process.y_stack.len().saturating_sub(*n as usize);
                process.y_stack.truncate(new_len);
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // is_eq_exact {fail, a, b}
            // ------------------------------------------------------------------
            Instruction::IsEqExact { fail, a, b } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                if av == bv {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_ge {fail, a, b}
            // ------------------------------------------------------------------
            Instruction::IsGe { fail, a, b } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                if av >= bv {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_lt {fail, a, b} -- branch to fail if a >= b.
            // ------------------------------------------------------------------
            Instruction::IsLt { fail, a, b } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                if av < bv {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_integer {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsInteger { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Int(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_atom {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsAtom { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Atom(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // gc_bif2 {fail, live, bif, a, b, dst}
            // ------------------------------------------------------------------
            Instruction::GcBif2 {
                fail,
                bif,
                a,
                b,
                dst,
                ..
            } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                match bif_table.dispatch(*bif, &[av, bv]) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // gc_bif1 {fail, live, bif, a, dst}
            // ------------------------------------------------------------------
            Instruction::GcBif1 {
                fail, bif, a, dst, ..
            } => {
                let av = eval_operand(a, process)?;
                match bif_table.dispatch(*bif, &[av]) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // bif2 {fail, bif, a, b, dst} -- non-GC form; identical dispatch.
            // ------------------------------------------------------------------
            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                match bif_table.dispatch(*bif, &[av, bv]) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // bif1 {fail, bif, a, dst} -- non-GC 1-arg form.
            // ------------------------------------------------------------------
            Instruction::Bif1 { fail, bif, a, dst } => {
                let av = eval_operand(a, process)?;
                match bif_table.dispatch(*bif, &[av]) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // bif0 {dest, dst} -- inline 0-arity BIF (no fail label).
            //
            // Used for BIFs like erlang:self/0 that have no arguments and
            // never fail. Dispatches against BifTable then ProcessBifTable
            // (same fallback chain as CallExt). The result goes into `dst`;
            // no call-stack manipulation because this is an inline BIF, not
            // a function call.
            // ------------------------------------------------------------------
            Instruction::Bif0 { dest, dst } => {
                let module_name = dest.module.atom().as_str();
                let func_name = dest.function.atom().as_str();
                // Try pure BIF table first.
                if let Some(bif_ref) = bif_table.lookup(module_name, func_name, 0) {
                    let result = bif_table
                        .dispatch(bif_ref, &[])
                        .map_err(InterpError::Exception)?;
                    store_register(*dst, result, process)?;
                    process.ip += 1;
                } else if let Some(ctx) = proc_ctx.as_mut() {
                    // Process-aware BIF fallback (e.g. erlang:self/0).
                    if let Some(idx) = ctx.process_bif_table.lookup(module_name, func_name, 0) {
                        let result = ctx
                            .process_bif_table
                            .dispatch(idx, &process.pid, &[], ctx.table)
                            .map_err(InterpError::Exception)?;
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    } else {
                        return Err(InterpError::UnsupportedInstruction { name: "bif0" });
                    }
                } else {
                    return Err(InterpError::UnsupportedInstruction { name: "bif0" });
                }
            }

            // ------------------------------------------------------------------
            // select_val {src, fail, cases}
            // ------------------------------------------------------------------
            Instruction::SelectVal { src, fail, cases } => {
                let v = eval_operand(src, process)?;
                let target = cases
                    .iter()
                    .find(|(case_val, _)| *case_val == v)
                    .map(|(_, label)| *label)
                    .unwrap_or(*fail);
                process.ip = resolve_label(module, target)?;
            }

            // ------------------------------------------------------------------
            // put_list {head, tail, dst} -- build [head | tail]
            // ------------------------------------------------------------------
            Instruction::PutList { head, tail, dst } => {
                let h = eval_operand(head, process)?;
                let t = eval_operand(tail, process)?;
                let cons = dreamvm_term::Term(dreamvm_term::Repr::Cons(Box::new((h, t))));
                store_register(*dst, cons, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // put_tuple {dst, elements} -- build a tuple
            // ------------------------------------------------------------------
            Instruction::PutTuple { dst, elements } => {
                let mut terms = Vec::with_capacity(elements.len());
                for elem in elements {
                    terms.push(eval_operand(elem, process)?);
                }
                let tuple = dreamvm_term::Term(dreamvm_term::Repr::Tuple(terms));
                store_register(*dst, tuple, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // get_tuple_element {src, index, dst}
            // ------------------------------------------------------------------
            Instruction::GetTupleElement { src, index, dst } => {
                let tuple_term = eval_operand(src, process)?;
                let elem = match &tuple_term.0 {
                    Repr::Tuple(elems) => {
                        let idx = *index as usize;
                        elems
                            .get(idx)
                            .cloned()
                            .ok_or(InterpError::UnsupportedInstruction {
                                name: "get_tuple_element",
                            })?
                    }
                    _other => {
                        return Err(InterpError::UnsupportedInstruction {
                            name: "get_tuple_element",
                        });
                    }
                };
                store_register(*dst, elem, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // is_tagged_tuple {fail, src, arity, tag}
            // ------------------------------------------------------------------
            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => {
                let v = eval_operand(src, process)?;
                let matches = match &v.0 {
                    Repr::Tuple(elems) => {
                        elems.len() == *arity as usize
                            && elems
                                .first()
                                .map(|t| matches!(&t.0, Repr::Atom(a) if a == tag))
                                .unwrap_or(false)
                    }
                    _ => false,
                };
                if matches {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_pid {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsPid { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Pid(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_list {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsList { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Nil | Repr::Cons(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_nil {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsNil { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Nil) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // swap {a, b} -- swap two registers
            // ------------------------------------------------------------------
            Instruction::Swap { a, b } => {
                // Read both, write both.
                let va = eval_register(*a, process)?;
                let vb = eval_register(*b, process)?;
                store_register(*a, vb, process)?;
                store_register(*b, va, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // test_heap {heap_need, live} -- no-op at v0.2
            // ------------------------------------------------------------------
            Instruction::TestHeap { .. } => {
                // Stop-the-world GC; no pre-allocation needed.
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // init_yregs {regs} -- zero the listed Y-register slots
            // ------------------------------------------------------------------
            Instruction::InitYregs { regs } => {
                let stack_len = process.y_stack.len();
                for &idx in regs {
                    let idx = idx as usize;
                    if idx < stack_len {
                        process.y_stack[stack_len - 1 - idx] = dreamvm_term::Term(Repr::Nil);
                    }
                    // Out-of-range: ignore; the slot was never allocated.
                }
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // send -- send X[1] to X[0]; requires ProcessBifCtx.
            //
            // X[0] = target Pid, X[1] = message.
            // Returns the message in X[0] per BEAM semantics.
            // ------------------------------------------------------------------
            Instruction::Send => {
                let to_term = process.x_regs[0].clone();
                let msg_term = process.x_regs[1].clone();

                let erl_pid = match &to_term.0 {
                    Repr::Pid(p) => p.inner().clone(),
                    _ => {
                        return Err(InterpError::Exception(
                            dreamvm_error::Exception::badarg_no_interner(),
                        ));
                    }
                };

                if let Some(ctx) = proc_ctx.as_mut() {
                    // Wake the target if it was waiting (ProcessTable::send
                    // sets its status back to Runnable; the scheduler's wake
                    // path re-enqueues it when it drains the wakeup list).
                    ctx.table.send(&erl_pid, msg_term.clone());
                    // Record any wakeup that needs to happen at scheduler level.
                    ctx.wakeups.push(erl_pid);
                }
                // Return the message per BEAM send/! semantics.
                process.x_regs[0] = msg_term;
                // `send` is a plain expression-yielding opcode (the result of
                // `Dest ! Msg` is `Msg`); no call frame was pushed.
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // loop_rec {fail, dst} -- peek at the mailbox head
            //
            // Signal drain (E2): before each LoopRec scan, drain the process's
            // signal queue. Signals checked preemptively here -- Exit signals
            // may kill the process (returning immediately), while Down/Monitor/
            // Link/Unlink signals update process state or deliver mailbox
            // messages.
            //
            // OTP: the middle-queue drain (`erts_proc_sig_receive_helper` in
            // `erl_proc_sig_queue.c:7716`, called from `msg_instrs.tab:88`)
            // is invoked when the mailbox is empty at the `loop_rec__` entry
            // point. DREAM mirrors this by draining before each `LoopRec`
            // dispatch.
            //
            // If the process has a message (after signal drain), put it in `dst`
            // and fall through. If no message, jump to `fail` (which should
            // reach a `wait`).
            //
            // Requires ProcessBifCtx to access the process's mailbox and signal
            // queue via the ProcessTable. If proc_ctx is None (single-process
            // mode without a scheduler), jump to fail unconditionally.
            // ------------------------------------------------------------------
            Instruction::LoopRec { fail, dst } => {
                // ---- Signal drain ----
                if let Some(ctx) = proc_ctx.as_mut() {
                    let caller_erl_pid = process.pid.inner().clone();
                    // Check for pending signals before touching the mailbox.
                    // Use a loop: drain all signals in the queue before
                    // proceeding to the message scan.
                    loop {
                        // Take the next signal from the process's signal queue.
                        let signal = ctx
                            .table
                            .get_mut(&caller_erl_pid)
                            .and_then(|p| p.next_signal());
                        match signal {
                            None => break, // Queue drained.
                            Some(Signal::Exit { from, reason, .. }) => {
                                // Deliver exit signal to this process.
                                //
                                // OTP: `handle_exit_signal` in
                                // `erl_proc_sig_queue.c:4633`.
                                //
                                // kill bypasses trap_exit; the process dies
                                // with reason `killed`.
                                //
                                // Normal exit with trap_exit=false: silently
                                // consumed (no effect, no message).
                                //
                                // Normal exit with trap_exit=true: converted
                                // to `{'EXIT', From, normal}` in the mailbox.
                                //
                                // Abnormal exit with trap_exit=false: process
                                // transitions to `Exiting(reason)`.
                                //
                                // Abnormal exit with trap_exit=true: converted
                                // to `{'EXIT', From, Reason}` in the mailbox.
                                // TODO(F1): When F1 migrates the synchronous
                                // `bif_exit_2` dispatch path to push Exit
                                // signals via `push_signal` instead of calling
                                // `deliver_exit_signal` directly, this arm will
                                // be the sole kill path for all exits. Verify
                                // then that `run_one`'s subsequent
                                // `exit_process` call (triggered by the
                                // Exception return below) does not double-
                                // propagate to links already visited by
                                // `deliver_exit_signal`'s link-set walk. The
                                // double-propagation is benign today (both walks
                                // are idempotent via `SignalDispatch`), but
                                // fragile once `exit_process` gains side-effects.
                                let died = if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                                    SignalDispatch::deliver_exit_signal(
                                        proc,
                                        &from,
                                        reason,
                                        ctx.atom_table,
                                    )
                                } else {
                                    false
                                };
                                if died {
                                    // Process is now Exiting -- stop executing.
                                    // Return an exception so the scheduler sees
                                    // the process as having exited abnormally.
                                    // The exact reason is already recorded in
                                    // the process's status; use `killed` as the
                                    // sentinel (the scheduler reads status, not
                                    // this term, for the actual reason).
                                    let killed_idx = ctx
                                        .atom_table
                                        .intern("killed")
                                        .expect("atom table cap exceeded");
                                    return Err(InterpError::Exception(
                                        dreamvm_error::Exception::exit(Term(Repr::Atom(
                                            killed_idx,
                                        ))),
                                    ));
                                }
                            }
                            Some(Signal::Down {
                                ref_id,
                                pid,
                                reason,
                            }) => {
                                // Convert to `{'DOWN', Ref, process, Pid, Reason}`
                                // and push into the regular mailbox.
                                //
                                // OTP: `convert_prepared_down_message` in
                                // `erl_proc_sig_queue.c`. DOWN signals always
                                // become mailbox messages regardless of
                                // trap_exit.
                                let msg = dreamvm_process::signal_queue::down_message(
                                    &ref_id,
                                    &pid,
                                    reason,
                                    ctx.atom_table,
                                );
                                if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                                    proc.mailbox.push(msg);
                                    // Waking self: the message we just pushed
                                    // will be visible to the upcoming LoopRec
                                    // scan below, so no explicit self-wakeup
                                    // is needed.
                                }
                            }
                            Some(Signal::Monitor { ref_id, by }) => {
                                // Record the incoming monitor in monitors_in.
                                //
                                // OTP: the monitor setup path in
                                // `erts_proc_sig_send_monitor` -- after the
                                // signal is received, the target process records
                                // the observer in its `monitors_in` table so it
                                // can deliver DOWN on exit.
                                if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                                    let observer_erl_pid = by.inner().clone();
                                    proc.monitors_in.insert(observer_erl_pid, ref_id);
                                }
                            }
                            Some(Signal::Link { from }) => {
                                // Insert the linker's pid into our links set.
                                //
                                // OTP: `erts_link_tree_insert` called on the
                                // receiver's link tree when processing a
                                // `ERTS_SIG_Q_OP_LINK` signal.
                                if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                                    let from_erl_pid = from.inner().clone();
                                    proc.links.insert(from_erl_pid);
                                }
                            }
                            Some(Signal::Unlink { from }) => {
                                // Remove the unlinker's pid from our links set.
                                //
                                // OTP: `erts_link_tree_delete` called on the
                                // receiver's link tree when processing a
                                // `ERTS_SIG_Q_OP_UNLINK` signal.
                                if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                                    let from_erl_pid = from.inner().clone();
                                    proc.links.remove(&from_erl_pid);
                                }
                            }
                        }
                    }
                }

                let has_msg = if let Some(ctx) = proc_ctx.as_mut() {
                    let caller_erl_pid = process.pid.inner().clone();
                    if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                        proc.mailbox.peek_current().is_some()
                    } else {
                        false
                    }
                } else {
                    false
                };

                if has_msg {
                    // Put the peeked message into dst. The message stays in the
                    // mailbox until remove_message (or loop_rec_end advances past it).
                    let msg = if let Some(ctx) = proc_ctx.as_mut() {
                        let caller_erl_pid = process.pid.inner().clone();
                        ctx.table
                            .get_mut(&caller_erl_pid)
                            .and_then(|p| p.mailbox.peek_current().cloned())
                            .unwrap_or(dreamvm_term::Term(Repr::Nil))
                    } else {
                        dreamvm_term::Term(Repr::Nil)
                    };
                    store_register(*dst, msg, process)?;
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // loop_rec_end {start} -- advance mailbox past current; retry
            // ------------------------------------------------------------------
            Instruction::LoopRecEnd { start } => {
                if let Some(ctx) = proc_ctx.as_mut() {
                    let caller_erl_pid = process.pid.inner().clone();
                    if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                        proc.mailbox.advance_save();
                    }
                }
                process.ip = resolve_label(module, *start)?;
            }

            // ------------------------------------------------------------------
            // remove_message -- remove the current message from the mailbox
            // ------------------------------------------------------------------
            Instruction::RemoveMessage => {
                if let Some(ctx) = proc_ctx.as_mut() {
                    let caller_erl_pid = process.pid.inner().clone();
                    if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                        proc.mailbox.consume_current();
                    }
                }
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // wait {start} -- block until a message arrives
            //
            // Returns WaitingForMessage so the scheduler can park the process.
            // The `start` label is the LoopRec instruction to resume at.
            // ------------------------------------------------------------------
            Instruction::Wait { start } => {
                let resume_ip = resolve_label(module, *start)?;
                return Err(InterpError::WaitingForMessage { resume_ip });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// eval_register -- read a Register (not Operand) by value
// ---------------------------------------------------------------------------

/// Read the value of a `Register` (not an `Operand`) from the process state.
///
/// Used by `Instruction::Swap` which takes two `Register` arguments rather
/// than `Operand` arguments. The semantics are identical to `eval_operand` for
/// the `Operand::Register` case.
fn eval_register<P: SchedulingPolicy>(
    reg: Register,
    process: &ProcessImpl<P>,
) -> Result<Term, InterpError> {
    eval_operand(&dreamvm_ir::Operand::Register(reg), process)
}

// ---------------------------------------------------------------------------
// eval_operand
// ---------------------------------------------------------------------------

/// Evaluate a source operand to its current `Term` value.
///
/// Returns [`InterpError::RegisterOutOfBounds`] for any out-of-range register
/// access. Per `docs/stewardship/resilience.md`: fail-fast at framework
/// invariants -- a correct IR never references a register outside the
/// allocated file.
fn eval_operand<P: SchedulingPolicy>(
    op: &Operand,
    process: &ProcessImpl<P>,
) -> Result<Term, InterpError> {
    match op {
        Operand::Literal(t) => Ok(t.clone()),
        Operand::Register(reg @ Register::X(idx)) => {
            let idx = *idx as usize;
            if idx < process.x_regs.len() {
                Ok(process.x_regs[idx].clone())
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
        Operand::Register(reg @ Register::Y(idx)) => {
            let stack_len = process.y_stack.len();
            let idx = *idx as usize;
            if idx < stack_len {
                Ok(process.y_stack[stack_len - 1 - idx].clone())
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// store_register
// ---------------------------------------------------------------------------

/// Write `v` into a destination register.
///
/// Returns [`InterpError::RegisterOutOfBounds`] for any out-of-range write.
/// Per `docs/stewardship/resilience.md`: fail-fast at framework invariants --
/// a correct IR never writes to a register outside the allocated file.
fn store_register<P: SchedulingPolicy>(
    reg: Register,
    v: Term,
    process: &mut ProcessImpl<P>,
) -> Result<(), InterpError> {
    match reg {
        Register::X(idx) => {
            let idx = idx as usize;
            if idx >= process.x_regs.len() {
                return Err(InterpError::RegisterOutOfBounds {
                    reg: Register::X(idx as u16),
                });
            }
            process.x_regs[idx] = v;
            Ok(())
        }
        Register::Y(idx) => {
            let idx = idx as usize;
            let stack_len = process.y_stack.len();
            if idx >= stack_len {
                return Err(InterpError::RegisterOutOfBounds {
                    reg: Register::Y(idx as u16),
                });
            }
            process.y_stack[stack_len - 1 - idx] = v;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// resolve_label
// ---------------------------------------------------------------------------

/// Resolve a `Label` to an instruction offset.
///
/// Returns `InterpError::InvalidLabel` if the label is not in the module's
/// offset table.
fn resolve_label(module: &DreamModule, label: Label) -> Result<usize, InterpError> {
    module
        .label_offsets
        .get(&label)
        .copied()
        .ok_or(InterpError::InvalidLabel(label))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{AtomLowerer, DreamModule, Instruction, Label, Operand, Register, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_term::{AtomIndex, Repr, Term};
    use std::collections::HashMap;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Build a fresh atom table for tests.
    fn make_atom_table() -> AtomTable {
        AtomTable::default()
    }

    /// AtomLowerer impl backed by an AtomTable.
    struct TableLowerer<'a>(&'a AtomTable);

    impl<'a> AtomLowerer for TableLowerer<'a> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
            self.0
                .intern(atom.as_str())
                .expect("atom table cap exceeded")
        }
    }

    /// Build the standard pipeline: bytes -> ModuleRepr -> DreamModule.
    fn load_module(bytes: &[u8], atom_table: &AtomTable, bif_table: &BifTable) -> DreamModule {
        let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
        let lowerer = TableLowerer(atom_table);
        lower(&module_repr, &lowerer, bif_table).expect("lower must succeed")
    }

    /// Make a test Pid.
    fn test_pid() -> Pid {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        Pid::new(erly_symbols::Pid::new(node, 0, 0, 0))
    }

    /// Convenience: run call_function with all the wiring.
    fn run_fixture(fixture: &str, function: &str, args: &[Term]) -> Result<Term, InterpError> {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        let module = load_module(bytes, &atom_table, &bif_table);
        let func_atom = atom_table.intern(function).expect("intern must succeed");
        call_function(&module, func_atom, args, &bif_table)
    }

    // -----------------------------------------------------------------------
    // Constructed-input unit tests: opcode-level coverage
    // -----------------------------------------------------------------------

    /// Build a minimal DreamModule from an instruction list (no functions).
    fn minimal_module(instructions: Vec<Instruction>) -> DreamModule {
        let atom_table = make_atom_table();
        let name = atom_table.intern("test").unwrap();
        let mut label_offsets = HashMap::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }
        DreamModule {
            name,
            functions: Vec::new(),
            instructions,
            label_offsets,
        }
    }

    fn make_process() -> Process {
        Process::new(test_pid())
    }

    // Move: literal-to-X copy
    #[test]
    fn move_literal_to_x() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(1),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        // X[0] must survive as the return value.
        process.x_regs[0] = Term::from(99i64);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Top-level return returns X[0]; we verify X[1] was written correctly.
        assert_eq!(process.x_regs[1], Term::from(42i64));
        assert_eq!(result, Term::from(99i64)); // X[0] unchanged
    }

    // Move: Literal to Y
    #[test]
    fn move_literal_to_y() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(7i64)),
                dst: Register::Y(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(0i64);
        process.ip = 0;
        // Let it run; just check Y[0] was written.
        let _ = run(&mut process, &module, &bif_table, None);
        // After Allocate pushes 1 slot and Move writes Y(0), the top of stack
        // holds 7.
        assert!(
            process
                .y_stack
                .last()
                .map(|t| t == &Term::from(7i64))
                .unwrap_or(false)
                || process
                    .y_stack
                    .first()
                    .map(|t| t == &Term::from(7i64))
                    .unwrap_or(false)
        );
    }

    // Allocate + Deallocate: stack grows and shrinks correctly
    #[test]
    fn allocate_deallocate_stack_balance() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 3,
                live: 0,
            },
            Instruction::Deallocate { n: 3 },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(1i64);
        process.ip = 0;
        run(&mut process, &module, &bif_table, None).unwrap();
        assert!(process.y_stack.is_empty());
    }

    // IsEqExact: equal values advance IP
    #[test]
    fn is_eq_exact_equal_values_falls_through() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        // Label 1 is the "fail" label -- we should NOT go there.
        let module = minimal_module(vec![
            // ip 0
            Instruction::IsEqExact {
                fail: Label(1),
                a: Operand::Literal(Term::from(5i64)),
                b: Operand::Literal(Term::from(5i64)),
            },
            // ip 1
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            // ip 2
            Instruction::Return,
            // ip 3: Label(1) -- never reached on equal values
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            // ip 5
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(
            result,
            Term::from(42i64),
            "equal values: should fall through"
        );
    }

    // IsEqExact: unequal values branch to fail label
    #[test]
    fn is_eq_exact_unequal_values_branches_to_fail() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            // ip 0
            Instruction::IsEqExact {
                fail: Label(1),
                a: Operand::Literal(Term::from(1i64)),
                b: Operand::Literal(Term::from(2i64)),
            },
            // ip 1: normal fall-through path (should not reach here)
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            // ip 2
            Instruction::Return,
            // ip 3: Label(1) -- fail branch
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(99i64)),
                dst: Register::X(0),
            },
            // ip 5
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(
            result,
            Term::from(99i64),
            "unequal values: should branch to fail"
        );
    }

    // IsEqExact: NO_FAIL + unequal => GuardFailedNoBranch
    #[test]
    fn is_eq_exact_no_fail_unequal_returns_guard_failed() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![Instruction::IsEqExact {
            fail: Label::NO_FAIL,
            a: Operand::Literal(Term::from(1i64)),
            b: Operand::Literal(Term::from(2i64)),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(matches!(err, InterpError::GuardFailedNoBranch));
    }

    // GcBif2: success path
    #[test]
    fn gc_bif2_success_writes_result() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        let module = minimal_module(vec![
            Instruction::GcBif2 {
                fail: Label::NO_FAIL,
                live: 2,
                bif: add_ref,
                a: Operand::Literal(Term::from(3i64)),
                b: Operand::Literal(Term::from(4i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(7i64));
    }

    // GcBif2: BIF failure with a fail label branches
    #[test]
    fn gc_bif2_failure_with_fail_label_branches() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        // Pass an atom as one argument -- addition on non-integers -> badarith.
        let bad_arg = {
            let idx = atom_table.intern("not_a_number").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            // ip 0: GcBif2 with fail label pointing at Label(1)
            Instruction::GcBif2 {
                fail: Label(1),
                live: 1,
                bif: add_ref,
                a: Operand::Literal(bad_arg),
                b: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            // ip 1: normal fall-through (must NOT be reached)
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 3: Label(1) -- fail branch
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(
            result,
            Term::from(-1i64),
            "BIF failure should branch to fail label"
        );
    }

    // GcBif2: BIF failure with NO_FAIL raises InterpError::Exception
    #[test]
    fn gc_bif2_failure_no_fail_raises_exception() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        let bad_arg = {
            let idx = atom_table.intern("not_a_number").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::GcBif2 {
                fail: Label::NO_FAIL,
                live: 1,
                bif: add_ref,
                a: Operand::Literal(bad_arg),
                b: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(
            matches!(err, InterpError::Exception(_)),
            "expected InterpError::Exception, got: {err:?}"
        );
    }

    // SelectVal: matching case
    #[test]
    fn select_val_matching_case_jumps() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            // ip 0: X[0] = 2; then select_val X[0]
            Instruction::Move {
                src: Operand::Literal(Term::from(2i64)),
                dst: Register::X(0),
            },
            // ip 1
            Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: Label(99),
                cases: vec![(Term::from(1i64), Label(1)), (Term::from(2i64), Label(2))],
            },
            // ip 2: Label(1) -- case 1 (should not reach)
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(10i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 5: Label(2) -- case 2 (should reach)
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(Term::from(20i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(20i64));
    }

    // SelectVal: no match falls through to fail label
    #[test]
    fn select_val_no_match_jumps_to_fail() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            // ip 0
            Instruction::Move {
                src: Operand::Literal(Term::from(99i64)),
                dst: Register::X(0),
            },
            // ip 1: no case matches 99
            Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: Label(1),
                cases: vec![(Term::from(1i64), Label(2))],
            },
            // ip 2: Label(2) -- case (unreachable here)
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 5: Label(1) -- fail
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(-1i64));
    }

    // Call / Return: call pushes frame and returns to correct IP
    #[test]
    fn call_and_return_resumes_correct_ip() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        // Module layout:
        //   ip 0: Label(1)      -- entry for caller
        //   ip 1: Call(1, L2)   -- call inner function at Label(2)
        //   ip 2: Return        -- top-level return (X[0] = result from inner)
        //   ip 3: Label(2)      -- inner function entry
        //   ip 4: Move(7 -> X0) -- inner sets X[0] = 7
        //   ip 5: Return        -- inner returns
        let module = minimal_module(vec![
            Instruction::Label { n: 1 }, // ip 0
            Instruction::Call {
                // ip 1
                arity: 0,
                label: Label(2),
            },
            Instruction::Return,         // ip 2
            Instruction::Label { n: 2 }, // ip 3
            Instruction::Move {
                // ip 4
                src: Operand::Literal(Term::from(7i64)),
                dst: Register::X(0),
            },
            Instruction::Return, // ip 5
        ]);
        let mut process = make_process();
        process.ip = 0; // start at Label(1)
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(7i64));
    }

    // CallOnly: tail call does not push a return frame
    #[test]
    fn call_only_does_not_push_return_frame() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            Instruction::Label { n: 1 }, // ip 0
            Instruction::CallOnly {
                // ip 1
                arity: 0,
                label: Label(2),
            },
            // ip 2: never reached (tail call, no return frame)
            Instruction::Return,
            Instruction::Label { n: 2 }, // ip 3
            Instruction::Move {
                // ip 4
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Return, // ip 5
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(42i64));
        // Call stack should be empty after a tail call that terminates.
        assert!(process.call_stack.is_empty());
    }

    // IsInteger: pass
    #[test]
    fn is_integer_passes_for_int() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Literal(Term::from(5i64)),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(1i64));
    }

    // IsInteger: fail
    #[test]
    fn is_integer_fails_for_atom() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let atom_val = {
            let idx = atom_table.intern("foo").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Literal(atom_val),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(0i64));
    }

    // IsAtom: pass
    #[test]
    fn is_atom_passes_for_atom() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let atom_val = {
            let idx = atom_table.intern("yes").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::IsAtom {
                fail: Label(1),
                src: Operand::Literal(atom_val),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(1i64));
    }

    // IsAtom: fail for integer
    #[test]
    fn is_atom_fails_for_integer() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();

        let module = minimal_module(vec![
            Instruction::IsAtom {
                fail: Label(1),
                src: Operand::Literal(Term::from(42i64)),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(0i64));
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: factorial
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_0_returns_1() {
        let result = run_fixture("factorial", "fact", &[Term::from(0i64)]).unwrap();
        assert_eq!(result, Term::from(1i64), "fact(0) must return 1");
    }

    #[test]
    fn factorial_1_returns_1() {
        let result = run_fixture("factorial", "fact", &[Term::from(1i64)]).unwrap();
        assert_eq!(result, Term::from(1i64), "fact(1) must return 1");
    }

    #[test]
    fn factorial_20_returns_correct_value() {
        let result = run_fixture("factorial", "fact", &[Term::from(20i64)]).unwrap();
        assert_eq!(
            result,
            Term::from(2_432_902_008_176_640_000i64),
            "fact(20) must return 2_432_902_008_176_640_000"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: arith
    // -----------------------------------------------------------------------

    #[test]
    fn arith_add() {
        let result = run_fixture("arith", "add", &[Term::from(3i64), Term::from(4i64)]).unwrap();
        assert_eq!(result, Term::from(7i64), "add(3, 4) must return 7");
    }

    #[test]
    fn arith_sub() {
        let result = run_fixture("arith", "sub", &[Term::from(10i64), Term::from(3i64)]).unwrap();
        assert_eq!(result, Term::from(7i64), "sub(10, 3) must return 7");
    }

    #[test]
    fn arith_mul() {
        let result = run_fixture("arith", "mul", &[Term::from(6i64), Term::from(7i64)]).unwrap();
        assert_eq!(result, Term::from(42i64), "mul(6, 7) must return 42");
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: compare
    //
    // Exercises the `compare` fixture: each function dispatches to a BIF
    // via GcBif2/Bif2 and returns the boolean atom result.
    // -----------------------------------------------------------------------

    /// Helper: make the atom `true` term using a freshly-interned table.
    fn atom_true(atom_table: &AtomTable) -> Term {
        let idx = atom_table.intern("true").unwrap();
        Term(Repr::Atom(idx))
    }

    /// Helper: make the atom `false` term.
    fn atom_false(atom_table: &AtomTable) -> Term {
        let idx = atom_table.intern("false").unwrap();
        Term(Repr::Atom(idx))
    }

    #[test]
    fn compare_eq_equal_integers_returns_true() {
        // eq(1, 1) -- erlang:==/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("eq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(1i64)],
            &bif_table,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "eq(1, 1) must return true");
    }

    #[test]
    fn compare_neq_different_integers_returns_true() {
        // neq(1, 2) -- erlang:/=/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("neq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(2i64)],
            &bif_table,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "neq(1, 2) must return true");
    }

    #[test]
    fn compare_lt_one_less_than_two_returns_true() {
        // lt(1, 2) -- erlang:</2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("lt").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(2i64)],
            &bif_table,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "lt(1, 2) must return true");
    }

    #[test]
    fn compare_gt_two_greater_than_one_returns_true() {
        // gt(2, 1) -- erlang:>/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("gt").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(2i64), Term::from(1i64)],
            &bif_table,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "gt(2, 1) must return true");
    }

    #[test]
    fn compare_exact_eq_int_and_float_returns_false() {
        // exact_eq(1, 1.0) -- erlang:=:=/2 -- returns false (no coercion)
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("exact_eq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term(Repr::Float(1.0))],
            &bif_table,
        )
        .unwrap();
        assert_eq!(
            result,
            atom_false(&atom_table),
            "exact_eq(1, 1.0) must return false (=:= has no numeric coercion)"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: guards
    //
    // Exercises the `guards` fixture: is_int/1, is_atom_/1, classify/1.
    // -----------------------------------------------------------------------

    #[test]
    fn guards_is_int_integer_returns_true() {
        // is_int(1) must return true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("is_int").unwrap();
        let result = call_function(&module, func, &[Term::from(1i64)], &bif_table).unwrap();
        assert_eq!(result, atom_true(&atom_table), "is_int(1) must return true");
    }

    #[test]
    fn guards_is_atom_atom_returns_true() {
        // is_atom_(foo) must return true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("is_atom_").unwrap();
        let foo_idx = atom_table.intern("foo").unwrap();
        let foo = Term(Repr::Atom(foo_idx));
        let result = call_function(&module, func, &[foo], &bif_table).unwrap();
        assert_eq!(
            result,
            atom_true(&atom_table),
            "is_atom_(foo) must return true"
        );
    }

    #[test]
    fn guards_classify_integer_returns_atom_integer() {
        // classify(1) must return the atom `integer`
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func = atom_table.intern("classify").unwrap();
        let result = call_function(&module, func, &[Term::from(1i64)], &bif_table).unwrap();
        let expected_idx = atom_table.intern("integer").unwrap();
        let expected = Term(Repr::Atom(expected_idx));
        assert_eq!(
            result, expected,
            "classify(1) must return the atom `integer`"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: exceptions
    // -----------------------------------------------------------------------

    #[test]
    fn exceptions_raise_error_surfaces_as_interp_error_exception() {
        let result = run_fixture("exceptions", "raise_error", &[Term::from(1i64)]);
        assert!(
            matches!(result, Err(InterpError::Exception(_))),
            "raise_error/1 must surface InterpError::Exception, got: {result:?}"
        );
    }

    #[test]
    fn exceptions_raise_error_class_is_error() {
        use dreamvm_error::Class;
        let result = run_fixture("exceptions", "raise_error", &[Term::from(1i64)]);
        match result {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(exc.class, Class::Error, "exception class must be Error");
            }
            other => panic!("expected InterpError::Exception, got: {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Reduction counter: factorial(5) decrements fcalls
    //
    // Critical #3: pins the v0.1 "decrement happens" guarantee. The absolute
    // delta is not asserted against an OTP oracle (that is C2 work); we only
    // assert that the counter moved in the correct direction.
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_5_decrements_fcalls() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func_atom = atom_table.intern("fact").unwrap();
        let func_ir = module
            .functions
            .iter()
            .find(|f| f.name == func_atom && f.arity == 1)
            .unwrap();
        let entry_ip = module.label_offsets[&func_ir.entry];

        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let inner_pid = erly_symbols::Pid::new(node, 0, 0, 0);
        let pid = Pid::new(inner_pid);
        let mut process = Process::new(pid);
        process.set_args(&[Term::from(5i64)]);
        process.ip = entry_ip;

        let initial_fcalls = process.fcalls;
        let result = run(&mut process, &module, &bif_table, None).unwrap();

        assert_eq!(result, Term::from(120i64), "fact(5) must return 120");
        assert!(
            process.fcalls < initial_fcalls,
            "fcalls must have decreased: initial={initial_fcalls}, final={}",
            process.fcalls
        );
    }

    // -----------------------------------------------------------------------
    // SchedulingPolicy: LatencyPolicy slot budget matches BEAM CONTEXT_REDS
    // -----------------------------------------------------------------------

    #[test]
    fn latency_policy_slot_budget_is_4000() {
        assert_eq!(
            LatencyPolicy::SLOT_BUDGET,
            4000,
            "LatencyPolicy::SLOT_BUDGET must match BEAM CONTEXT_REDS (4000)"
        );
    }

    #[test]
    fn latency_policy_process_initial_fcalls_matches_slot_budget() {
        let pid = test_pid();
        let process = Process::new(pid);
        assert_eq!(
            process.fcalls,
            LatencyPolicy::SLOT_BUDGET,
            "ProcessImpl<LatencyPolicy>::new must initialise fcalls to SLOT_BUDGET"
        );
    }

    #[test]
    fn dispatcher_new_runs_factorial_20() {
        // Exercises Dispatcher::<LatencyPolicy>::new() and .run() directly,
        // giving Dispatcher real test coverage rather than letting it sit as
        // dead substrate.
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func_atom = atom_table.intern("fact").expect("intern");

        // Locate the entry point and wire up a process manually so we can
        // call Dispatcher::run rather than the call_function_with_policy
        // convenience wrapper.
        let func_ir = module
            .functions
            .iter()
            .find(|f| f.name == func_atom && f.arity == 1)
            .expect("fact/1 must be in the factorial fixture");
        let entry_ip = module.label_offsets[&func_ir.entry];

        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let inner_pid = erly_symbols::Pid::new(node, 0, 0, 0);
        let pid = Pid::new(inner_pid);
        let mut process = Process::new(pid);
        process.set_args(&[Term::from(20i64)]);
        process.ip = entry_ip;

        let dispatcher = Dispatcher::<LatencyPolicy>::new();
        let result = dispatcher
            .run(&mut process, &module, &bif_table, None)
            .unwrap();
        assert_eq!(
            result,
            Term::from(2_432_902_008_176_640_000i64),
            "Dispatcher::<LatencyPolicy>::run fact(20) must return 2432902008176640000"
        );
    }

    // -----------------------------------------------------------------------
    // Error variant coverage
    //
    // Each InterpError variant has at least one test that drives it.
    // -----------------------------------------------------------------------

    // InstructionPointerOutOfRange: IP points past end of instruction stream.
    #[test]
    fn error_instruction_pointer_out_of_range() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        // Empty module -- IP 0 is already out of range.
        let module = minimal_module(vec![]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(
            matches!(err, InterpError::InstructionPointerOutOfRange { .. }),
            "expected InstructionPointerOutOfRange, got: {err:?}"
        );
    }

    // InvalidLabel: Call with a label not in the module.
    #[test]
    fn error_invalid_label() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        // Label(999) is never defined in this module.
        let module = minimal_module(vec![Instruction::Call {
            arity: 0,
            label: Label(999),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(
            matches!(err, InterpError::InvalidLabel(_)),
            "expected InvalidLabel, got: {err:?}"
        );
    }

    // GuardFailedNoBranch: IsEqExact with NO_FAIL and unequal operands.
    // (Already tested above as `is_eq_exact_no_fail_unequal_returns_guard_failed`;
    // included here for completeness of the error-coverage matrix.)

    // RegisterOutOfBounds: Move from a Y-register that was never allocated.
    #[test]
    fn error_register_out_of_bounds_y_read() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        // Y(999) without a preceding Allocate -- the Y stack is empty.
        let module = minimal_module(vec![Instruction::Move {
            src: Operand::Register(Register::Y(999)),
            dst: Register::X(0),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(
            matches!(err, InterpError::RegisterOutOfBounds { .. }),
            "expected RegisterOutOfBounds, got: {err:?}"
        );
    }

    // RegisterOutOfBounds: Move to an X-register beyond the 1024 allocation.
    #[test]
    fn error_register_out_of_bounds_x_write() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        // X(9999) is past the 1024-slot allocation.
        let module = minimal_module(vec![Instruction::Move {
            src: Operand::Literal(Term::from(1i64)),
            dst: Register::X(9999),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        assert!(
            matches!(err, InterpError::RegisterOutOfBounds { .. }),
            "expected RegisterOutOfBounds, got: {err:?}"
        );
    }

    // FunctionNotFound: call_function with a name not in the module.
    #[test]
    fn error_function_not_found() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = load_module(bytes, &atom_table, &bif_table);
        let missing = atom_table.intern("nonexistent_fn_xyz").unwrap();
        let err = call_function(&module, missing, &[Term::from(1i64)], &bif_table).unwrap_err();
        assert!(
            matches!(err, InterpError::FunctionNotFound { .. }),
            "expected FunctionNotFound, got: {err:?}"
        );
    }

    // Exception: already tested via exceptions_raise_error_surfaces_as_interp_error_exception.

    // -----------------------------------------------------------------------
    // CallExt: BIF dispatch returns inline; IP advances to next instruction.
    //
    // Substantive #6: verifies CallExt does NOT push a return frame (BIF
    // returns inline via Result) and that the result lands in X[0].
    // -----------------------------------------------------------------------

    #[test]
    fn call_ext_is_integer_returns_true() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();

        // Build the is_integer/1 ExtFunc target.
        let erlang_mod = atom_table.intern("erlang").unwrap();
        let is_integer_fn = atom_table.intern("is_integer").unwrap();
        let dest = dreamvm_ir::ExtFunc {
            module: erlang_mod,
            function: is_integer_fn,
            arity: 1,
        };

        // Module layout:
        //   ip 0: Move(42 -> X[0])   -- put the argument in X[0]
        //   ip 1: Call(1, Label(1))  -- push return frame, jump to inner stub
        //   ip 2: Return             -- top-level return (X[0] = result)
        //   ip 3: Label(1)           -- inner stub entry
        //   ip 4: CallExt(1, erlang:is_integer/1)
        //   ip 5: Return             -- return from inner stub
        let module = minimal_module(vec![
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Call {
                arity: 1,
                label: Label(1),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::CallExt { arity: 1, dest },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        let expected_idx = atom_table.intern("true").unwrap();
        assert_eq!(
            result,
            Term(Repr::Atom(expected_idx)),
            "CallExt erlang:is_integer/1 on 42 must return true"
        );
    }

    // -----------------------------------------------------------------------
    // ProcessImpl field / method unit tests
    // -----------------------------------------------------------------------

    /// `set_exception` stores the exception on the process.
    ///
    /// The dispatch loop consumes it via `process.exception.take()` after
    /// a BIF wrapper returns `Term::NON_VALUE`. This test verifies the basic
    /// store path without a running dispatch loop.
    #[test]
    fn set_exception_populates_field() {
        let mut process = make_process();
        let exc = Exception::badarg_no_interner();
        assert!(
            process.exception.is_none(),
            "no exception before set_exception"
        );
        process.set_exception(exc);
        assert!(
            process.exception.is_some(),
            "exception must be populated after set_exception"
        );
    }

    /// `charge_reductions` saturates at zero (via `saturating_sub`) and does
    /// not wrap into positive territory under large charges.
    ///
    /// `LatencyPolicy::SLOT_BUDGET` is 4000. Charging more than the budget
    /// must leave `fcalls <= 0`, not wrap to a large positive value.
    #[test]
    fn charge_reductions_saturates_at_zero() {
        let mut process = make_process();
        // Set a known fcalls value well below the overcharge.
        process.fcalls = 10;
        // Charge more than the remaining budget; saturating_sub clamps to 0
        // (for u32 -> i32 subtraction via saturating_sub on i32).
        process.charge_reductions(100);
        assert!(
            process.fcalls <= 0,
            "charge_reductions must saturate: fcalls={} after overcharge",
            process.fcalls
        );
    }

    // -----------------------------------------------------------------------
    // dispatch_loop -> ProcessBifTable fallback: erlang:self/0
    //
    // Validates the full fallback chain end-to-end:
    //   CallExt(erlang:self/0)
    //   -> BifTable miss
    //   -> ProcessBifTable lookup
    //   -> bif_self_0
    //   -> returns caller Pid as Term
    //
    // self/0 is the ideal test case: no allocations, never raises, and the
    // returned value (the caller Pid) can be compared exactly.
    // -----------------------------------------------------------------------

    /// Construct a minimal DreamModule that contains one function entry and a
    /// single `CallExt` to `erlang:self/0`, then run it with a `ProcessBifCtx`
    /// and assert the result equals the caller's Pid.
    ///
    /// Module layout:
    ///   ip 0: Label(1)          -- function entry marker
    ///   ip 1: CallExt(0, erlang:self/0)  -- X[0] = caller Pid; advance to ip 2
    ///   ip 2: Return                     -- pop empty stack; return X[0]
    #[test]
    fn dispatch_loop_process_bif_fallback_self_returns_caller_pid() {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
        use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label};
        use dreamvm_process::{ProcessTable, SpawnOpts};
        use std::collections::HashMap;
        use std::sync::Arc;

        let atom_table = Arc::new(AtomTable::default());

        // Intern the atoms we need.
        let mod_name = atom_table.intern("test_self").expect("intern");
        let erlang_atom = atom_table.intern("erlang").expect("intern");
        let self_atom = atom_table.intern("self").expect("intern");
        let fn_name = atom_table.intern("do_self").expect("intern");

        // Build the instruction stream:
        //   ip 0: Label(1)
        //   ip 1: CallExt { arity: 0, dest: erlang:self/0 }
        //   ip 2: Return
        let dest = ExtFunc {
            module: erlang_atom,
            function: self_atom,
            arity: 0,
        };
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt { arity: 0, dest },
            Instruction::Return,
        ];

        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);

        let module = DreamModule {
            name: mod_name,
            functions: vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        };

        // Wire up process table and spawn a caller Pid into it so ProcessBifCtx
        // has a real table reference. The caller Pid is the Pid we attach to the
        // Process; bif_self_0 returns it.
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);

        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        // Build the Process with the caller's Pid and set IP to the entry label.
        let mut process = Process::new(caller_pid.clone());
        process.ip = 0; // Label(1) is at ip 0

        let mut ctx = ProcessBifCtx {
            table: &mut process_table,
            process_bif_table: &process_bif_table,
            atom_table: &atom_table,
            spawn_requests: Vec::new(),
            wakeups: Vec::new(),
            signal_wakeups: Vec::new(),
        };

        let result =
            dispatch_loop::<LatencyPolicy>(&mut process, &module, &bif_table, Some(&mut ctx))
                .expect("dispatch_loop must succeed");

        // The result must be a Pid equal to the caller's Pid.
        assert!(
            matches!(&result.0, Repr::Pid(p) if p == &caller_pid),
            "dispatch_loop ProcessBifTable fallback for erlang:self/0 must return the caller Pid; \
             got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // BifProcess::apply_fun stub: ProcessImpl<LatencyPolicy>
    //
    // Verifies that the v0.4 P3 stub raises a well-formed
    // `apply_fun_not_yet_implemented` error exception when invoked on a
    // real `ProcessImpl<LatencyPolicy>`. A1 (opcode coverage) replaces the
    // stub with a real dispatcher entry once make_fun3 / call_fun /
    // call_fun2 are implemented.
    // -----------------------------------------------------------------------

    /// Calling `apply_fun` on a `ProcessImpl<LatencyPolicy>` returns
    /// `Err(Exception)` with class `Error` and reason atom
    /// `apply_fun_not_yet_implemented`.
    ///
    /// This pins the stub contract: A4 (higher-order BIFs) can write against
    /// the trait surface today; runtime callers receive a typed exception
    /// until A1 lands the real implementation.
    #[test]
    fn apply_fun_stub_returns_not_yet_implemented_exception() {
        use dreamvm_bif_traits::BifProcess;
        use dreamvm_error::Class;

        let mut process = make_process();
        let fun_term = Term::from(42i64); // non-fun; stub ignores the value
        let result = process.apply_fun(&fun_term, &[]);

        let exc = result.expect_err("apply_fun stub must return Err");
        assert_eq!(
            exc.class,
            Class::Error,
            "apply_fun stub exception class must be Error"
        );
        // Reason (value field) must be the atom `apply_fun_not_yet_implemented`.
        let expected_atom = erly_symbols::Atom::from_utf8(b"apply_fun_not_yet_implemented")
            .expect("valid ASCII atom");
        assert!(
            matches!(&exc.value.0, Repr::Atom(a) if a.atom() == &expected_atom),
            "apply_fun stub reason must be atom `apply_fun_not_yet_implemented`; got: {:?}",
            exc.value
        );
    }
}
