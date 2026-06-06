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

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_bif_lists::HoBifTable as ListsHoBifTable;
use dreamvm_bif_maps::HoBifTable as MapsHoBifTable;
use dreamvm_bif_maps::{resume_maps_update_with_3, resume_maps_update_with_4};
use dreamvm_error::{ApplyFunContinuation, BifReturn, EtsFoldKind, Exception};
use dreamvm_ets::resume_ets_fold;
use dreamvm_ets::{EtsBifTable, EtsHoBifTable, EtsRegistry};
use dreamvm_ir::{
    BsConstructSegment, BsFieldFlags, BsMatchCommand, DreamModule, ExtFunc, FReg, Instruction,
    Label, Operand, Register,
};
use dreamvm_persistent_term::PersistentTermTable;
use dreamvm_process::{DebugFuture, ProcessTable, Signal, SignalDispatch, SystemTaskKind};
use dreamvm_term::{AtomIndex, BifRef, FunClosure, Pid, Port as DreamPort, Repr, Term};
use thiserror::Error;

mod dispatch;
mod dispatch_trace;

use dispatch_trace::{DispatchOutcome, TracePidGuard, trace as trace_dispatch};

pub use dispatch_trace::{trace_autoload_entry, trace_autoload_error, trace_autoload_exit};

// ---------------------------------------------------------------------------
// Chain B -- call trace emission helper (part f)
// ---------------------------------------------------------------------------

/// Emit a `{trace, Tracee, call, {M, F, Args}}` event if the process has
/// `TRACE_CALLS` set and a matching trace_pattern exists.
///
/// This is a free function (not a method) so it can be called from inside
/// borrow-checker-constrained contexts where `self` is already borrowed.
///
/// OTP: `erts_trace_call` in `erl_trace.c`.
/// DREAM: Chain B part (f) -- call event emission.
fn maybe_emit_call_trace(
    table: &mut ProcessTable,
    current_pid: &erly_symbols::Pid,
    module: &str,
    function: &str,
    arity: u32,
    args: &[Term],
) {
    use dreamvm_bif_erlang::trace::{call_trace_active, emit_call_event};
    use dreamvm_process::trace_flags::{TRACE_ARITY_ONLY, TRACE_CALLS};

    // NOTE: `maybe_increment_call_count` is called by the caller (at the
    // dispatch site in op_call_ext) BEFORE this function, unconditionally.
    // Do not call it here to avoid double-counting.

    let (trace_flags, tracer) = {
        let Some(proc) = table.get(current_pid) else {
            return;
        };
        (proc.flags.trace_flags, proc.flags.tracer.clone())
    };

    if trace_flags & TRACE_CALLS == 0 {
        return;
    }
    if !call_trace_active(trace_flags, module, function, arity) {
        return;
    }
    let Some(tracer_pid) = tracer else {
        return;
    };

    let args_term = if trace_flags & TRACE_ARITY_ONLY != 0 {
        Term(Repr::Int(arity as i64))
    } else {
        let mut list = Term::nil();
        for arg in args.iter().rev() {
            list = Term(Repr::Cons(Box::new((arg.clone(), list))));
        }
        list
    };

    emit_call_event(table, current_pid, &tracer_pid, module, function, args_term);
}

// ---------------------------------------------------------------------------
// InitArgs -- the parsed command-line flags `init:get_argument/1` reads back.
// ---------------------------------------------------------------------------

/// The parsed `init:get_argument/1` / `init:get_arguments/0` flag table.
///
/// Mirrors OTP's contract: each flag name maps to a list of value-lists,
/// one entry per occurrence on the command line (the same flag can appear
/// multiple times). Flag names are stored without their leading `-`/`+`
/// since OTP's `init:get_argument(progname)` looks up `progname`, not
/// `-progname`.
///
/// Also carries the plain arguments populated by `-extra` on the command
/// line. OTP semantics: everything after the first `-extra` token is
/// treated as a plain argument; multiple `-extra` occurrences accumulate
/// their tokens in order; the full list is what `init:get_plain_arguments/0`
/// returns (`erts/preloaded/src/init.erl:344-347`, `parse_boot_args/1`).
///
/// Constructed by the CLI from the parsed `erly_config::VmArgs` and
/// threaded through the scheduler into each slot's [`ProcessBifCtx`]. A
/// missing flag is represented by absence from the map -- the lookup site
/// returns OTP's `error` shape.
#[derive(Debug, Clone, Default)]
pub struct InitArgs {
    /// Flag name (without leading `-`/`+`) -> per-occurrence value lists.
    pub flags: HashMap<String, Vec<Vec<String>>>,
    /// Plain arguments from `-extra` on the command line.
    ///
    /// OTP: everything after `-extra` is plain args; multiple `-extra`
    /// occurrences accumulate in order (see `init.erl:parse_boot_args/1`
    /// and the `-extra` docs at `init.erl:115-139`). Empty when no
    /// `-extra` flag was present. Returned as-is by
    /// `init:get_plain_arguments/0`.
    pub plain_arguments: Vec<String>,
}

impl InitArgs {
    /// Empty -- the no-flags-supplied default. Boot paths that don't run
    /// through the CLI (unit tests, `call_function`) carry this shape.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from an iterator of `(flag_name, args)` pairs. Same-named flags
    /// preserve source order: each occurrence appends a value-list. Flag
    /// names that start with `-` or `+` get the leading sigil stripped so
    /// the lookup key matches OTP's `init:get_argument(progname)` shape.
    pub fn from_pairs<I, S>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (S, Vec<String>)>,
        S: AsRef<str>,
    {
        let mut flags: HashMap<String, Vec<Vec<String>>> = HashMap::new();
        for (name, args) in pairs {
            let key = name.as_ref();
            let key = key
                .strip_prefix('-')
                .or_else(|| key.strip_prefix('+'))
                .unwrap_or(key)
                .to_owned();
            flags.entry(key).or_default().push(args);
        }
        Self {
            flags,
            plain_arguments: Vec::new(),
        }
    }

    /// Attach plain arguments (the `-extra` tail) to this `InitArgs`.
    ///
    /// Returns `self` with `plain_arguments` set to `args`, enabling a
    /// builder-style call at construction sites that have both flag pairs and
    /// plain args to record.
    pub fn with_plain_arguments(mut self, args: Vec<String>) -> Self {
        self.plain_arguments = args;
        self
    }

    /// Lookup a flag by name. Returns the list of per-occurrence value
    /// lists if the flag was present, else `None`.
    pub fn get(&self, name: &str) -> Option<&Vec<Vec<String>>> {
        self.flags.get(name)
    }
}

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
    /// Higher-order `lists:*` BIF dispatch table (v0.4 A4).
    ///
    /// Checked as a third fallback in `CallExt` / `CallExtOnly` when neither
    /// the main `BifTable` nor the `ProcessBifTable` has a match. `None`
    /// means HO lists BIFs are disabled for this slot (returns
    /// `UnsupportedInstruction` on match attempt).
    pub lists_ho_bif_table: Option<&'a ListsHoBifTable>,
    /// Higher-order `maps:*` BIF dispatch table (v0.4 A4).
    ///
    /// Same fallback position as `lists_ho_bif_table`. `None` means HO maps
    /// BIFs are disabled for this slot.
    pub maps_ho_bif_table: Option<&'a MapsHoBifTable>,
    /// ETS BIF dispatch table (A5: ets:* MFA wiring).
    ///
    /// When `Some`, the dispatch loop routes `ets:*` external calls through
    /// `ets_registry` via `EtsBifTable`. When `None`, `ets:*` calls return
    /// `UnsupportedInstruction` (same as any other unregistered MFA).
    ///
    /// Separate from `process_bif_table` because the context type is
    /// `EtsRegistry` rather than `ProcessTable`. The V0.4 single-scheduler
    /// design makes this a simple `Option<&mut EtsRegistry>` -- no locking
    /// needed since the scheduler runs one process slot at a time.
    pub ets_bif_table: Option<&'a EtsBifTable>,
    /// The per-VM ETS registry, required when `ets_bif_table` is `Some`.
    ///
    /// `None` when ETS is not configured (e.g. single-function call paths
    /// via `call_function` that do not need ETS). Must be `Some` when
    /// `ets_bif_table` is `Some`.
    pub ets_registry: Option<&'a mut EtsRegistry>,
    /// The per-scheduler port table, required for port BIF dispatch.
    ///
    /// When `Some`, the dispatch loop intercepts `erlang:open_port/2`,
    /// `erlang:port_command/2`, `erlang:port_close/1`, `erlang:port_connect/2`,
    /// and `erlang:port_info/1,2` and routes them into this port table via
    /// the `dreamvm_port::ops::*` functions. `None` means port BIFs return
    /// `UnsupportedInstruction` (same as any other unregistered MFA).
    ///
    /// Paired with `EtsRegistry` in shape: the scheduler holds the authoritative
    /// `PortTable` and borrows it into each slot's `ProcessBifCtx`. Same-layer
    /// DAG edge (both layer 7); `dreamvm-port` does not depend on `dreamvm-interp`.
    ///
    /// OTP: `open_port`, `port_command`, etc. are BIFs dispatched from
    /// `erts/preloaded/src/erlang.erl`; the C BEAM's `io.c` / `erl_port.c`
    /// handle them. DREAM's equivalent is `dreamvm_port::ops::*`.
    pub port_table: Option<&'a mut dreamvm_port::PortTable>,
    /// Higher-order ETS BIF dispatch table (A5 fix-pass: ets:foldl/3, ets:foldr/3).
    ///
    /// When `Some`, the dispatch loop routes `ets:foldl/3` and `ets:foldr/3`
    /// external calls through this table. `None` means HO ETS BIFs are disabled
    /// for this slot (returns `UnsupportedInstruction` on match attempt).
    pub ets_ho_bif_table: Option<&'a EtsHoBifTable>,
    /// Module table for cross-module `call_ext`/`call_ext_only` dispatch.
    ///
    /// When `Some`, the dispatch loop resolves non-BIF external calls by
    /// looking up the target module in this table and calling into it
    /// directly (same `ProcessImpl`, switching execution to the target
    /// module's instruction stream via a `ReturnFrame` save/restore).
    ///
    /// When `None`, cross-module user-code calls return
    /// `UnsupportedInstruction` (same as the v0.1-v0.3 behaviour).
    ///
    /// The `Arc` is cloned by the scheduler when constructing `ProcessBifCtx`
    /// so all processes on the same scheduler share the same module table
    /// (same as the atom table sharing pattern).
    ///
    /// OTP: the BEAM emulator has `code_ix` (current/old generation) plus
    /// a per-module export table. DREAM's `Arc<HashMap>` is the single-
    /// generation equivalent for v0.4.
    pub module_table: Option<Arc<std::collections::HashMap<AtomIndex, Arc<DreamModule>>>>,
    /// The node's runtime code server + search path (D1b).
    ///
    /// When `Some`, the dispatch loop intercepts `code:*` external calls
    /// (`ensure_loaded/1`, `load_file/1`, `which/1`, `get_path/0`,
    /// `add_path/1`, `add_paths/1`, `add_pathz/1`, `priv_dir/1`, `lib_dir/1`)
    /// and routes them into this Rust registry -- the analogue of the `ets:*`
    /// and `application_controller:*` interceptions. `None` disables the
    /// interception (unit-test call paths with no code server).
    ///
    /// OTP runs `code` as the `code_server` gen_server; DREAM intercepts the
    /// `code:*` API as native BIFs over the same registry the auto-load hook
    /// uses, so a `code:ensure_loaded/1` call and an implicit
    /// undefined-function auto-load share one code path + module table.
    ///
    /// Threaded as two flat borrows (matching the `ets_bif_table` /
    /// `ets_registry` pairing) rather than a nested struct, so the lifetimes
    /// stay covariant like the other `Option<&'a mut _>` fields. `None`
    /// disables the `code:*` interception.
    pub code_server: Option<&'a mut dreamvm_code_server::CodeServer>,
    /// The ordered `ebin` search dirs for the `code:*` BIFs (paired with
    /// `code_server`). `Some` together with `code_server` or both `None`.
    pub code_path: Option<&'a mut dreamvm_code_server::CodePath>,
    /// The parsed command-line flag table read back by
    /// `init:get_argument/1` and `init:get_arguments/0`.
    ///
    /// `None` for unit-test call paths that never set flags; the dispatcher
    /// then sees only the synthesised entries (`mode -> ["embedded"]`,
    /// `root -> [<otp_root>]` when derivable from the code path,
    /// `nouser -> []`). With `Some(args)` the dispatcher additionally
    /// honours every flag the operator passed on the command line.
    pub init_args: Option<&'a InitArgs>,
    /// Modules loaded *during* the current slot via the `code:ensure_loaded`
    /// / `code:load_file` intercepts. Drained by the scheduler at slot end
    /// into `Scheduler::module_table` so the next process's `ctx` snapshot
    /// observes the load without going through the auto-load hook.
    ///
    /// `splice_module_table` updates THIS slot's `ctx.module_table`
    /// snapshot eagerly (so same-slot dispatch sees the new module); this
    /// list propagates the same updates to the scheduler's authoritative
    /// table at the slot boundary. Without it, a cross-slot first-touch of
    /// the freshly-loaded module would miss `Scheduler::module_table`,
    /// trigger the auto-load hook, observe the code server already has the
    /// module, splice it -- an extra roundtrip per cross-slot first
    /// reference. Same drain pattern `spawn_requests` and `wakeups` use.
    pub loaded_modules: Vec<Arc<DreamModule>>,
    /// Pending halt request from `init:stop/{0,1}` or `init:reboot/0`.
    ///
    /// When the intercepted `init:stop(N)` / `init:stop()` / `init:reboot()`
    /// call sets this to `Some(code)`, the scheduler drains it at slot end
    /// and surfaces `RunResult::HaltRequested(code)`. The daemon maps it to
    /// the OS exit code.
    ///
    /// Convention: `code >= 0` is an `init:stop(N)` exit code (0 for
    /// `stop/0`); `code < 0` (specifically -1) signals `init:reboot/0`
    /// (daemon exits with code 1 so heart / systemd restarts the node).
    ///
    /// `None` means no halt was requested this slot.
    pub halt_request: Option<&'a mut Option<i32>>,
    /// Per-VM persistent-term store (Chain S Phase 1).
    pub persistent_term_table: Option<Arc<PersistentTermTable>>,
    /// Per-VM scheduler configuration (Chain S Phase 1).
    pub scheduler_info: Option<SchedulerInfo>,
}

/// Per-VM scheduler info for `erlang:system_info/1` (Chain S Phase 1).
#[derive(Debug, Clone, Copy)]
pub struct SchedulerInfo {
    /// Total scheduler count (`schedulers` / `schedulers_online`). Currently 1.
    pub scheduler_count: u32,
    /// ID of the scheduler driving this slot (`scheduler_id`). Currently 1.
    pub scheduler_id: u32,
    /// Whether SMP is enabled (`smp_support`). Currently false.
    pub smp_support: bool,
    /// Distribution buffer busy limit in bytes (`+zdbbl`).
    ///
    /// OTP default: 1 048 576 bytes (1 MB, `ERTS_DE_BUSY_LIMIT` in
    /// `erts/emulator/beam/dist.h`). Surfaced by
    /// `erlang:system_info(dist_buf_busy_limit)`.
    pub dist_buf_busy_limit: u64,
}

impl Default for SchedulerInfo {
    fn default() -> Self {
        Self {
            scheduler_count: 1,
            scheduler_id: 1,
            smp_support: false,
            // OTP default: ERTS_DE_BUSY_LIMIT = 1024*1024 bytes.
            // Source: erts/emulator/beam/dist.h line 213.
            dist_buf_busy_limit: 1_048_576,
        }
    }
}

// ---------------------------------------------------------------------------
// Test-only ProcessBifCtx constructor
// ---------------------------------------------------------------------------

#[cfg(test)]
impl<'a> ProcessBifCtx<'a> {
    /// Build a minimal `ProcessBifCtx` for unit tests.
    ///
    /// All optional/vector fields are set to `None` / `Vec::new()`. Tests that
    /// need a non-default field (e.g. `init_args`, `halt_request`,
    /// `ets_bif_table`) override it with a direct field assignment after
    /// construction.
    pub fn for_test(
        table: &'a mut ProcessTable,
        process_bif_table: &'a ProcessBifTable,
        atom_table: &'a AtomTable,
    ) -> Self {
        ProcessBifCtx {
            table,
            process_bif_table,
            atom_table,
            spawn_requests: Vec::new(),
            wakeups: Vec::new(),
            signal_wakeups: Vec::new(),
            lists_ho_bif_table: None,
            maps_ho_bif_table: None,
            ets_bif_table: None,
            ets_registry: None,
            port_table: None,
            ets_ho_bif_table: None,
            module_table: None,
            code_server: None,
            code_path: None,
            loaded_modules: Vec::new(),
            init_args: None,
            halt_request: None,
            persistent_term_table: None,
            scheduler_info: None,
        }
    }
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
    /// - `LatencyPolicy`: 1 (identity, DENOM = 1).
    /// - `ThroughputPolicy`: 1 (yields 10x less via DENOM = 10).
    /// - A free-cost pool: set NUMERATOR = 0 (saturating_mul yields 0;
    ///   DENOM stays 1 or any nonzero value -- division never fires).
    const COST_MULTIPLIER_NUMERATOR: u32;

    /// BIF cost scaling: denominator. Must always be > 0.
    ///
    /// To express a zero-cost pool, set NUMERATOR = 0 (saturating_mul yields 0
    /// regardless of denominator). Do NOT use DENOMINATOR = 0 -- that relies on
    /// checked_div protection and conflates "free pool" with "divide-by-zero."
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
    /// BEAM-faithful per-instruction reduction cost.
    ///
    /// Guard-test instructions (`is_integer`, `is_atom`, `is_nil`, etc.) and
    /// comparison guards (`is_eq_exact`, `is_lt`, `is_ge`, `is_ne_exact`,
    /// `is_eq`, `is_ne`) are zero-cost in OTP's reduction model.
    ///
    /// OTP source: `erts/emulator/beam/beam_emu.c` -- guard-test opcodes are
    /// not charged in `c_p->fcalls` (they decrement only by the instruction
    /// overhead which the BEAM ignores for these). The BEAM Compiler Summary
    /// (beam_emu.h) lists guard BIFs as cost-free instructions. Guard-BIF
    /// zero-cost is the K3 reduction-cost model cluster backlog item.
    #[inline(always)]
    fn cost(op: &Instruction) -> u32 {
        match op {
            // Type-test guard instructions: zero-cost.
            Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::IsTuple { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. } => 0,
            // Comparison guard instructions: zero-cost.
            Instruction::IsEqExact { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. } => 0,
            // Receive-loop instructions: zero-cost via the dispatch model.
            //
            // OTP reference: `erts/emulator/beam/emu/msg_instrs.tab` --
            // `i_loop_rec` uses `-no_next` (no standard NEXT reduction charge)
            // and jumps to `loop_rec__` via goto, which charges nothing.
            // `loop_rec_end` also uses goto to `loop_rec__` after an explicit
            // `FCALLS--`. The net OTP cost is: 0 for LoopRec (no NEXT),
            // 1 for LoopRecEnd (explicit FCALLS--). DREAM mirrors this by
            // setting both to 0 here and charging 1 explicitly inside
            // `op_loop_rec_end`.
            Instruction::LoopRec { .. } | Instruction::LoopRecEnd { .. } => 0,
            // All other instructions: 1 reduction (uniform BEAM model).
            _ => 1,
        }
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
    #[error("instruction pointer out of range: ip={ip} module={module}")]
    InstructionPointerOutOfRange {
        /// The out-of-range IP value.
        ip: usize,
        /// The module the dispatcher tried to fetch from. Names *which*
        /// module's instructions array the IP fell off the end of -- the
        /// difference between "the IP is past the end of erlang.beam"
        /// (probably real) and "the IP is past the end of a small caller
        /// module, but the IP is a valid IP in some other module" (a real
        /// bug: a popped Return frame's `(return_ip, return_module)`
        /// desync, where the popped IP is valid for the frame's pusher-
        /// module but the current `cur_module` is a different module the
        /// dispatcher then mis-indexes).
        module: String,
    },

    /// The interpreter encountered an opcode or sub-operation it does not
    /// implement.
    ///
    /// `opcode` is the BEAM genop number (1-191, sourced from OTP
    /// `lib/compiler/src/genop.tab`). Opcode 0 is a sentinel for
    /// interpreter-internal errors that are not tied to a specific BEAM opcode
    /// (dispatch edge-cases, runtime invariant violations).
    ///
    /// `name` disambiguates sub-operations within an opcode (e.g. separate
    /// bitstring alignment checks within `bs_match` opcode 182). Tests can
    /// pattern-match on `opcode` for precise opcode-level assertions and use
    /// `name` for sub-operation specifics.
    ///
    /// The v0.3 `String` form was free-form and required string grep in tests.
    /// The v0.4 `name: &'static str` form added machine-readable names but no
    /// numeric opcode. This structured form completes the transition.
    #[error("unsupported instruction: {name} (opcode {opcode})")]
    UnsupportedInstruction {
        /// BEAM genop number (OTP genop.tab, 1-191). 0 = interpreter-internal.
        opcode: u32,
        /// Sub-operation name within the opcode, or the opcode name itself.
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

    /// The process exhausted its reduction budget (or called `erlang:yield/0`)
    /// at a reduction boundary and surrendered the scheduler slot.
    ///
    /// This is not an error; it is BEAM's cooperative-preemption path. The
    /// scheduler re-enqueues the process as `Runnable` (it is NOT parked, unlike
    /// [`Self::WaitingForMessage`]) and resumes it at `resume_ip` on a later
    /// slot, after running other runnable processes.
    ///
    /// `resume_ip` is the instruction that was about to execute when the budget
    /// hit zero -- the yield check fires before the instruction body runs, so
    /// the process resumes by re-fetching and executing that same instruction.
    ///
    /// OTP: the C BEAM checks `c_p->fcalls` at every function-call boundary; when
    /// it goes non-positive the process is rescheduled (`erts_schedule` in
    /// `erl_process.c`). `erlang:yield/0` forces this by setting `c_p->fcalls = 0`
    /// (`bif.c` `yield_0`).
    #[error("process yielded (resume ip: {resume_ip})")]
    Yielded {
        /// Instruction pointer to resume at when the scheduler reschedules the
        /// process. Points at the not-yet-executed instruction at the moment of
        /// the yield.
        resume_ip: usize,
    },

    /// The process executed a `wait_timeout` with a finite, positive timeout
    /// and an empty mailbox: it must park AND arm a receive-after timer.
    ///
    /// Like [`Self::WaitingForMessage`] the process parks, but the scheduler
    /// additionally arms a [`dreamvm_timer::DeliveryKind::ReceiveTimeout`]
    /// timer at `now + timeout_ms`. Two wakeup paths then exist:
    /// - a message arrives first -> resume at `resume_ip` (the `LoopRec`), retry
    ///   the match, and cancel the timer if the match succeeds;
    /// - the timer fires first -> resume at `timeout_ip` (the `timeout` opcode
    ///   after `wait_timeout`), running the `after` clause.
    ///
    /// `infinity` and the message-already-present cases never produce this
    /// variant: `infinity` parks via [`Self::WaitingForMessage`] (no timer) and
    /// a present message falls through without parking. A zero timeout falls
    /// through to `timeout_ip` immediately without parking.
    ///
    /// OTP: `wait.src` / `wait.int` (`emu/msg_instrs.tab`) call
    /// `erts_set_proc_timer_*` and stash `$NEXT_INSTRUCTION` in
    /// `c_p->def_arg_reg[0]`; `wait.execute` sets `c_p->i` to the `LoopRec`
    /// label `L1` and `goto do_schedule`.
    #[error(
        "process waiting with timeout (resume ip: {resume_ip}, timeout ip: {timeout_ip}, timeout_ms: {timeout_ms})"
    )]
    WaitingForTimeout {
        /// Instruction pointer to resume at when a message arrives (the
        /// `LoopRec` label).
        resume_ip: usize,
        /// Instruction pointer to resume at when the timer fires (the `timeout`
        /// opcode immediately after `wait_timeout`).
        timeout_ip: usize,
        /// Relative timeout in monotonic milliseconds. The scheduler computes
        /// the absolute deadline as `now_ms() + timeout_ms`.
        timeout_ms: u64,
    },

    /// The process called a blocking I/O BIF that trapped (K1): the BIF spawned
    /// a tokio task to drive the async operation and registered its result
    /// channel in `dreamvm_resources::async_bif`, then signalled this trap via
    /// the trap-intent thread-local rather than blocking the scheduler thread.
    ///
    /// The scheduler parks the process in the DISTINCT `ProcessStatus::TrapWaiting`
    /// state -- NOT `Waiting`. Unlike a `receive`-parked process (which must wake
    /// on any message), a trap-parked process must wake ONLY when its async op
    /// completes: its IP is already advanced past the call and `X[0]` holds a
    /// placeholder, so a message/signal/monitor-DOWN arriving mid-trap must not
    /// resume it (that would yield the placeholder instead of the real result).
    /// When the op completes, `resume_completed_traps` writes the result into
    /// `X[0]` and resumes at `resume_ip`. See `docs/design/03-concurrency-run-loop.md`.
    ///
    /// `resume_ip` is the instruction *after* the `CallExt`/`CallExtOnly` that
    /// invoked the trapping BIF -- the same offset a synchronous BIF would
    /// advance to, so on resume the process continues exactly as if the BIF had
    /// returned its value directly.
    ///
    /// This is DREAM's analogue of OTP's `ERTS_BIF_YIELD` / trap convention
    /// (`erts/emulator/beam/bif.h`): a BIF that cannot complete in one slice
    /// sets up a continuation and yields the scheduler.
    #[error("process trapped on async BIF (resume ip: {resume_ip})")]
    Trapped {
        /// Instruction pointer to resume at when the async operation completes.
        resume_ip: usize,
        /// In-flight trap future. Produced by a `BifReturn::Trap` BIF; always
        /// present (the global-registry bridge state was removed in task #4
        /// chunk 6).
        future: DebugFuture,
    },

    /// The process called `erlang:hibernate/3` (`Module:Function(Args)`): it
    /// DISCARDS the call stack, GC-shrinks the heap, and becomes purely
    /// message-driven. On the next message it re-enters at `Module:Function`
    /// with a collapsed stack -- it never returns to the hibernate caller.
    ///
    /// Unlike [`Self::WaitingForMessage`] (which resumes at the instruction
    /// after the call with the stack intact -- the `erlang:hibernate/0`
    /// OTP-28 contract), the dispatch loop has already performed the stack
    /// discard before raising this: `call_stack`, `y_stack`, and `catch_stack`
    /// are emptied, `x_regs[0..arity]` hold the expanded resume arguments,
    /// `ip` is the resolved `Module:Function/arity` entry, and
    /// `dispatch_module` points at the resume module. The scheduler only needs
    /// to (1) run the hibernate full-sweep GC with the resume args as live
    /// roots, (2) set `task.interp.ip = resume_ip`, and (3) park the process
    /// awaiting a message.
    ///
    /// `resume_ip` is the `Module:Function/arity` entry offset (NOT the
    /// post-call instruction). `resume_args` are the expanded `Args` terms,
    /// passed to the scheduler so the hibernate GC can root them (OTP
    /// `garbage_collect_hibernate` full-sweeps with `p->arg_reg[0..arity]` as
    /// roots, `erl_gc.c`).
    ///
    /// OTP: `erlang:hibernate/3` -> `erts_hibernate` (`beam_common.c`):
    /// saves args to `arg_reg`, sets `c_p->stop = c_p->hend - CP_SIZE` (stack
    /// discard), `c_p->catches = 0`, full-sweep GCs, and deschedules; the wake
    /// path re-enters via `beam_run_process` applying the stored MFA. The BIF
    /// never returns (`bif.c` `hibernate_3`).
    #[error("process hibernating (resume ip: {resume_ip})")]
    Hibernate {
        /// Resolved `Module:Function/arity` entry-point offset to resume at
        /// when a message arrives.
        resume_ip: usize,
        /// Expanded resume arguments (`Args`), passed so the scheduler's
        /// hibernate full-sweep GC can root them.
        resume_args: Vec<Term>,
    },

    /// A cross-module call/apply targeted a module that is not in the
    /// `module_table`: the auto-load hook (D1b). This is NOT a fault and NOT yet
    /// `undef`; it is the interpreter's analogue of OTP's
    /// `error_handler:undefined_function/3` trap. The scheduler resolves
    /// `module` on the code path, loads + registers it, then RE-RUNS the slot at
    /// `resume_ip` (the SAME call instruction) so the now-loaded module
    /// dispatches normally. Only if the code server cannot resolve the `.beam`
    /// does the scheduler inject the real `undef` exception and re-run, so the
    /// caller's `fail`/catch semantics apply unchanged.
    ///
    /// `resume_ip` is the offset of the call/apply instruction itself (NOT the
    /// instruction after it): on resume the dispatch loop re-fetches and
    /// re-executes that instruction, this time finding the module present.
    ///
    /// OTP: when the loader has no export for an MFA, the emulator calls
    /// `error_handler:undefined_function(Module, Func, Args)`, which calls
    /// `code:ensure_loaded(Module)` and, on success, re-applies the MFA
    /// (`lib/kernel/src/error_handler.erl:undefined_function/3`). DREAM hoists
    /// the `ensure_loaded` step to the scheduler (the code server lives at the
    /// same layer but the interpreter does not depend on it) and re-runs the
    /// instruction in place of re-applying.
    #[error("module not loaded (auto-load): {module:?} (resume ip: {resume_ip})")]
    ModuleNotLoaded {
        /// The target module atom whose `.beam` must be resolved + loaded.
        module: AtomIndex,
        /// Instruction pointer to resume at after the module is loaded -- the
        /// offset of the call/apply instruction itself, re-executed in place.
        resume_ip: usize,
    },

    /// A higher-order BIF returned `BifReturn::ApplyFunCall { cont }` (#54).
    ///
    /// Analogous to [`Self::Trapped`] for async I/O BIFs. The dispatcher
    /// raises this when a BIF wants the scheduler to park the process with a
    /// continuation so the closure body can run through the normal preemptible
    /// dispatch loop on the next scheduler slot.
    ///
    /// The scheduler handles this by:
    /// 1. Installing `cont` on `Process.pending_apply_fun`.
    /// 2. Setting `process.status = ProcessStatus::ApplyFunWaiting`.
    /// 3. Setting `task.interp.ip = closure_entry_ip` (not `resume_ip`; the
    ///    closure runs first).
    /// 4. Parking the process.
    ///
    /// `resume_ip` is stored on `PendingApplyFun.resume_ip` so the scheduler
    /// can return there after the HO BIF's resume hook produces a final result.
    ///
    /// No BIF body emits `BifReturn::ApplyFunCall` in chunks 1-3 (infrastructure
    /// install). The arm compiles cleanly; it becomes reachable from chunk 4
    /// onward when `maps:update_with` and `ets:foldl/foldr` are migrated.
    #[error(
        "apply_fun call requested by HO BIF (closure ip: {closure_entry_ip}, resume ip: {resume_ip})"
    )]
    ApplyFunRequested {
        /// The instruction pointer at the closure's entry label.
        /// Set by `ProcessImpl::setup_closure_entry`; the scheduler writes
        /// this into `task.interp.ip` so the closure runs from the start.
        closure_entry_ip: usize,
        /// Instruction pointer to resume at when the HO BIF completes.
        /// Set to the post-BIF-call IP so the process continues execution
        /// after the entire HO BIF (not just the closure) finishes.
        /// Stored on `PendingApplyFun.resume_ip`; the task ip is set to
        /// `closure_entry_ip` instead.
        resume_ip: usize,
        /// The HO BIF's typed iteration continuation, to be stored on
        /// `Process.pending_apply_fun` by the scheduler.
        ///
        /// Boxed to keep `InterpError` within clippy's `result_large_err`
        /// budget. `ApplyFunContinuation` carries Vec fields per variant;
        /// inlining would add ~160 bytes to every `Err` arm.
        cont: Box<ApplyFunContinuation>,
    },

    /// The closure body returned via the `APPLY_FUN_RETURN_SENTINEL` barrier
    /// while `pending_apply_fun` is `Some` (#54 chunks 4-5).
    ///
    /// Raised by the `Return` opcode (and the tail-call BIF sentinel arm) when
    /// they pop the sentinel frame and observe that `pending_apply_fun` is
    /// currently installed. Signals to the scheduler that the closure finished
    /// normally; the scheduler takes the continuation, calls the HO BIF resume
    /// hook with `result` (the closure's return value from X[0]), and either
    /// installs the next iteration or resumes the process at `resume_ip`.
    ///
    /// Distinct from `DispatchStep::Halt` so the dispatch_loop trampoline can
    /// route this to the scheduler without exiting cleanly (which would trigger
    /// the normal-process-exit path).
    #[error("apply_fun closure returned (result sentinel hit)")]
    ApplyFunSentinelHit {
        /// The closure's return value (from X[0] at sentinel pop time).
        result: dreamvm_term::Term,
    },
}

// ---------------------------------------------------------------------------
// DispatchStep -- outcome of a single dispatch_instr call
// ---------------------------------------------------------------------------

/// The outcome of a single [`Dispatcher::dispatch_instr`] call.
///
/// Most opcode arms return `Continue` (implicit fall-through to the next
/// instruction). The remaining variants carry the data the trampoline needs
/// to either finalize the slot (Halt) or save state and return a
/// pause-variant to the scheduler (Yield/Wait/WaitTimeout/Hibernate/
/// ModuleNotLoaded). Async-BIF traps surface directly as
/// `Err(InterpError::Trapped { future })` without going through a
/// `DispatchStep` variant.
#[derive(Debug)]
pub enum DispatchStep {
    /// Advance to the next iteration of the dispatch trampoline.
    Continue,
    /// The process executed a `return` with an empty call stack (or popped
    /// the `apply_fun` sentinel): the term in `x_regs[0]` is the final result.
    Halt(Term),
    /// Reduction-boundary yield: the process surrendered its scheduler slot.
    Yield {
        /// IP to resume at on the next scheduler slot.
        resume_ip: usize,
    },
    /// The process parked on a receive (empty mailbox, no timeout).
    Wait {
        /// IP to resume at when a message arrives (the `LoopRec` label).
        resume_ip: usize,
    },
    /// The process parked on a receive with a finite timeout.
    WaitTimeout {
        /// IP to resume at when a message arrives (the `LoopRec` label).
        resume_ip: usize,
        /// IP to resume at when the timer fires (the `timeout` opcode).
        timeout_ip: usize,
        /// Relative timeout in monotonic milliseconds.
        timeout_ms: u64,
    },
    /// The process called `erlang:hibernate/3`.
    Hibernate {
        /// Resolved `Module:Function/arity` entry-point offset.
        resume_ip: usize,
        /// Expanded resume arguments for the hibernate GC.
        resume_args: Vec<Term>,
    },
    /// A cross-module call targeted a module not yet in the module table.
    ModuleNotLoaded {
        /// The target module atom to auto-load.
        module: AtomIndex,
        /// IP of the call instruction to re-execute after the load.
        resume_ip: usize,
    },
}

// ---------------------------------------------------------------------------
// ReturnFrame
// ---------------------------------------------------------------------------

/// Sentinel `return_ip` pushed by `apply_fun` to mark the inner dispatch_loop's
/// stack boundary.
///
/// When the closure body executes `Return` (with an otherwise-empty inner
/// call_stack), it pops this sentinel; the `Return` handler then exits the
/// recursive `dispatch_loop` cleanly instead of falling through into the
/// outer caller's bytecode (which would happen if we let `Return` pop the
/// next outer frame).
///
/// Why this is necessary: `apply_fun` reuses the caller's `ProcessImpl`,
/// including `call_stack`. Without a barrier, a closure that ends in
/// `Return` would pop the outer frame and the inner loop would keep
/// executing in the outer context -- corrupting the calling HO BIF.
///
/// Picked as `usize::MAX` because that value cannot be a real `return_ip`
/// (a module's instruction stream is bounded well below `usize::MAX`).
pub const APPLY_FUN_RETURN_SENTINEL: usize = usize::MAX;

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
    /// Cross-module return: the module that owns `return_ip`.
    ///
    /// `None` for intra-module calls (the common case; zero overhead).
    /// `Some(module)` for cross-module calls: after `Return`, the dispatch
    /// loop switches the active module to this before continuing.
    ///
    /// OTP: in the C BEAM every return address is a machine-code pointer that
    /// implicitly refers to the correct module. DREAM's IP is a slot offset
    /// within a `DreamModule::instructions` Vec, so cross-module returns need
    /// an explicit module tag.
    pub return_module: Option<Arc<DreamModule>>,
    /// Y-register watermark of the *caller* at the moment `Call` was executed.
    ///
    /// Restored on `Return` so that the caller's y-frame is exactly as it was
    /// before the call, regardless of what the callee did to `y_top` via its
    /// own Allocate / Deallocate / Trim sequence.
    ///
    /// ## Why this is necessary
    ///
    /// OTP's BEAM stores the continuation pointer (CP) ON the Y-stack between
    /// frames. `Deallocate N` advances the E-pointer by N+1 words (N Y-slots
    /// and the CP), which inherently unwinds back to the caller's frame
    /// boundary. DREAM separates the CP into `call_stack` (a Vec of
    /// `ReturnFrame`), so `Deallocate N` only moves the `y_top` watermark by
    /// N. If a tail-recursive call uses `call_last K Label M` where M < the
    /// callee's `allocate N` count (the "partial deallocation" pattern emitted
    /// by the Erlang compiler when `trim` precedes `call_last`), the
    /// re-entered callee's `allocate P` + `deallocate Q; return` sequence
    /// leaves `y_top` at a level that does not match what the original caller
    /// set up, corrupting its Y-register reads on return.
    ///
    /// Saving `caller_y_top` and restoring it on `Return` mirrors what OTP
    /// achieves through the CP-on-stack layout: the caller's frame boundary
    /// is always recovered on return, independent of what the callee did.
    ///
    /// ## Sentinel frames
    ///
    /// For [`APPLY_FUN_RETURN_SENTINEL`] frames and test-construction frames
    /// that do not participate in the call/return y_top protocol, this field
    /// is `0`. The sentinel check in `op_return` / `tail_return_step` returns
    /// early before the restore, so the value is never used in those paths.
    pub caller_y_top: usize,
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
    ///
    /// `y_stack.len() >= y_top` always. Slots in `y_stack[y_top..]` are
    /// *latent*: they hold data preserved across an inner-catch shrink.
    /// Only `y_stack[..y_top]` is logically live; only that range is
    /// indexed by the Y(idx) read/write paths.
    pub y_stack: Vec<Term>,
    /// Logical Y-stack depth (the watermark).
    ///
    /// Invariant: `y_stack.len() >= y_top` at all times.
    ///
    /// `Allocate` increments `y_top` (and grows `y_stack` if needed).
    /// `Deallocate` / `Trim` / `raise_exception` decrement `y_top` but
    /// never truncate `y_stack`, so data above the watermark is preserved
    /// for outer-catch restoration.  Y(idx) reads/writes are bounds-checked
    /// against `y_top`, not `y_stack.len()`.
    ///
    /// OTP analogue: BEAM's E-pointer advances on Deallocate without
    /// freeing the memory above it; DREAM's `y_top` watermark mirrors that.
    pub y_top: usize,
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
    /// Pending exception consumed at the START of each dispatcher slot.
    ///
    /// ## Writers
    ///
    /// 1. **Trap-error resume** (`dreamvm-sched::resume_completed_traps`): when a
    ///    blocking I/O BIF's future resolves with `Err(exc)`, the scheduler stores
    ///    the exception here and re-enqueues the process. The next `Dispatcher::run`
    ///    entry drains it before executing any instruction.
    ///
    /// 2. **`#[bif]` pool/JIT wrappers** (`BifProcess::set_exception`): the
    ///    pool-monomorphized wrappers (`bif_X_bif<P>`) call `set_exception` when
    ///    the inner BIF returns `Err(exc)`. This path is not yet wired into the
    ///    interpreter (the shim path through `BifTable::dispatch` returns
    ///    `Err(Exception)` directly and never touches this field), but the
    ///    slot-entry drain handles it correctly when the pool path is connected.
    ///
    /// ## Consumer
    ///
    /// `Dispatcher::run()` calls `self.process.exception.take()` at slot entry
    /// before the main instruction loop. If an exception is present it is routed
    /// through `raise_exception` (consulting catch/try frames) exactly as if the
    /// trapping BIF had returned `Err(exc)` via a normal instruction dispatch.
    ///
    /// ## Invariant
    ///
    /// `None` at process creation. Must be `None` on every `set_exception` call
    /// (enforced by the `assert!` in `set_exception`): a stale unhandled exception
    /// signals that the dispatch loop forgot to drain the previous one.
    pub exception: Option<Exception>,
    /// Catch/try frame stack.
    ///
    /// Pushed by `catch` and `try` opcodes; popped by `catch_end`, `try_end`,
    /// and `try_case`. When an exception propagates, the dispatch loop scans
    /// this stack to find the nearest handler frame and unwinds to it.
    ///
    /// Each frame carries the handler label (to jump to) and the call-stack
    /// depth at the time the frame was pushed (for unwinding the call stack).
    ///
    /// OTP: in the C BEAM each `catch` pushes a handler address into a Y
    /// register slot; `c_p->catches` tracks the count. DREAM uses an explicit
    /// side-stack so the dispatch loop can scan it without walking Y registers.
    pub catch_stack: Vec<dreamvm_error::CatchFrame>,
    /// Parallel stack: the `Arc<DreamModule>` that was active when each catch/try
    /// frame was pushed. Entries map 1:1 to `catch_stack` entries.
    ///
    /// Cross-module exception unwinding: when an exception is raised inside a
    /// callee that was entered via a cross-module call (e.g. `gen:init_it2` calls
    /// `ApplyLast` targeting `gen_server`), the handler lives in the caller's
    /// module (e.g. `proc_lib`). Without this stack, `raise_exception` would use
    /// the *current* module to resolve the handler label -- which is wrong and
    /// produces spurious `function_clause` errors when Label N maps to a different
    /// function in the foreign module.
    ///
    /// OTP: the C BEAM carries the handler IP as an absolute pointer so
    /// module-switching is transparent. DREAM uses module-relative label offsets,
    /// so the module must be captured at frame-push time.
    pub module_catch_stack: Vec<Arc<DreamModule>>,
    /// Shared reference to the current module, set by `dispatch_loop` at entry.
    ///
    /// Needed by `BifProcess::apply_fun` which is called from BIF code (e.g.
    /// `lists:map/2`) and must re-enter the dispatch loop to invoke a closure.
    /// The `Arc` is clone-cheap (O(1) refcount) so re-entering is low-overhead.
    ///
    /// `None` until the first `dispatch_loop` entry; set lazily at entry time.
    /// Reset to `None` in `ProcessImpl::new` so fresh processes start without a
    /// stale reference.
    pub module: Option<Arc<DreamModule>>,
    /// Shared reference to the BIF dispatch table, set by `dispatch_loop` at entry.
    ///
    /// Required by `BifProcess::apply_fun` for the same reason as `module`:
    /// recursive dispatch from BIF code needs the BIF table. Set alongside
    /// `module` at `dispatch_loop` entry.
    pub bif_table: Option<Arc<dreamvm_bif_erlang::BifTable>>,
    /// Shared reference to the global module table, set by `dispatch_loop` at
    /// entry when the scheduler provides a `ProcessBifCtx`.
    ///
    /// Used by `BifProcess::apply_fun` to look up the closure's defining
    /// module (per the closure's `module` atom) so a fun created in module A
    /// can be invoked from a BIF called by a process whose home module is B
    /// (e.g. `supervisor:check_startspec` calls `lists:all(Fun, ...)` from a
    /// process whose entry module was `proc_lib`).
    ///
    /// `None` for processes that never receive a `ProcessBifCtx` (e.g.
    /// dispatch tests without a scheduler). In that case `apply_fun` falls
    /// back to `process.module` -- correct for same-module closures.
    ///
    /// OTP: the C BEAM uses absolute code pointers so closure resolution is
    /// implicit; the closure's `ErlFunEntry` already points at the right
    /// instruction. DREAM's module-relative IP needs an explicit table lookup.
    pub module_table: Option<Arc<std::collections::HashMap<AtomIndex, Arc<DreamModule>>>>,
    /// Process dictionary (OTP: `erlang:get/1`, `erlang:put/2`, `erlang:erase/*`).
    ///
    /// A `Vec<(Term, Term)>` keyed by arbitrary terms. Lookup uses
    /// `Term::cmp_equiv_eq` for BEAM-correct key equality (numeric coercion
    /// per `==`). The dict is deliberately not a `HashMap`: the BEAM process
    /// dict is typically small (< 20 entries in gen_server internals), so the
    /// linear scan is faster than hash overhead.
    ///
    /// OTP: `erts/emulator/beam/bif.c` -- `put_2`, `get_1`, `erase_1`,
    /// `get_keys_0`, `get_keys_1`.
    pub pdict: Vec<(Term, Term)>,
    /// Current cross-module dispatch module.
    ///
    /// Tracks the module that `cur_module` was set to during cross-module
    /// `CallExt`/`CallExtOnly`/`erlang:apply` dispatch. Persists across
    /// scheduler park/wake cycles so the dispatch loop can restore `cur_module`
    /// to the correct module when a process resumes after being parked in a
    /// `receive` inside a cross-module callee.
    ///
    /// ## Why this is separate from `module`
    ///
    /// `process.module` is the HOME module of the entry function -- used by
    /// `apply_fun` to resolve closure labels. It never changes during a
    /// process's lifetime.  `dispatch_module` is the CURRENT active module:
    /// it changes on every cross-module call/return so the next resume
    /// starts executing in the right instruction stream.
    ///
    /// `None` until the first cross-module dispatch; `Some(m)` thereafter
    /// and kept up-to-date by the dispatch loop.
    ///
    /// OTP: the C BEAM uses absolute code pointers so there is no
    /// "current module" to persist; the IP implicitly identifies the module.
    /// DREAM's module-relative IP requires an explicit save.
    pub dispatch_module: Option<Arc<DreamModule>>,
    /// Nested-`apply_fun` recursion depth.
    ///
    /// `BifProcess::apply_fun` re-enters [`dispatch_loop`] on the Rust/C
    /// stack to run a closure body via the synchronous fallback path.  This
    /// path is still active for:
    ///
    /// - **External funs** (`fun M:F/A` references): `apply_fun_inner` drives
    ///   these via a recursive `dispatch_loop` call since `setup_closure_entry`
    ///   returns `Ok(None)` for them (no label to set up asynchronously).
    /// - **Any HO BIF that has not yet been migrated** to the
    ///   `BifReturn::ApplyFunCall` trap+resume shape (all migrated at v0.5).
    ///
    /// The migrated HO BIFs (`ets:foldl/foldr`, `maps:update_with/{3,4}`)
    /// use `setup_closure_entry` + `ApplyFunCall` and do NOT increment this
    /// counter -- their closure bodies run through the normal preemptible
    /// dispatch loop without Rust-stack recursion.
    ///
    /// Without a bound on the synchronous path, a chain of external-fun calls
    /// that re-enter `apply_fun` (~10k deep) blows the OS stack and segfaults
    /// the VM -- strictly worse than a typed, catchable error.
    ///
    /// This counter increments on `apply_fun` entry and decrements once the
    /// nested call returns, covering both the normal-return AND the
    /// exception-unwind (`Err`) paths so a caught `system_limit` never leaves
    /// the counter stuck high. When it would exceed [`APPLY_FUN_MAX_DEPTH`],
    /// `apply_fun` raises a catchable `error:system_limit` instead of
    /// recursing, matching OTP's "fail rather than die" stance on resource
    /// exhaustion (`erts/emulator/beam/beam_common.c` sets `freason =
    /// SYSTEM_LIMIT`, reason atom `am_system_limit`).
    ///
    /// Reset to 0 in [`ProcessImpl::new`].
    pub apply_fun_depth: u32,
    /// Floating-point register bank (`FR0..FRn`).
    ///
    /// BEAM evaluates float expressions in a register bank held separate from
    /// the X/Y register files; these hold raw `f64` doubles, never boxed
    /// `Term`s. Populated by `fconv`/`fmove`-into-FR, read/written by
    /// `fadd`/`fsub`/`fmul`/`fdiv`/`fnegate`, and drained back to an X/Y
    /// register by `fmove`-from-FR. They are transient -- live only within a
    /// single float-expression instruction sequence -- so they are never a GC
    /// root and are not snapshotted across yields.
    ///
    /// **Grow-on-demand** rather than a fixed-size array: the modern OTP
    /// compiler uses very few float registers per expression (the v0.5
    /// fixtures touch FR0/FR1), and a fresh `Vec` costs nothing for processes
    /// that never run float code. A write to `FRn` grows the bank to `n + 1`,
    /// matching the access pattern of the loader-validated bytecode. OTP's
    /// emulator uses a fixed bank sized at build time (`MAX_REG` float slots);
    /// DREAM's grow-on-demand `Vec` is observationally identical for valid
    /// bytecode and avoids a magic constant.
    ///
    /// OTP source: `erts/emulator/beam/erl_process.h` (`freg` array on the
    /// process struct); `float_instrs.tab` reads/writes via the `fr` operand.
    pub fr_regs: Vec<f64>,
    /// Auto-load failure hint (D1b).
    ///
    /// When the scheduler tries to satisfy an [`InterpError::ModuleNotLoaded`]
    /// signal by resolving `<module>.beam` on the code path and FAILS (the file
    /// does not exist -- OTP `{error, nofile}`), it records the module here and
    /// re-runs the slot. On the re-run the dispatch loop, seeing the same module
    /// still absent AND matching this hint, raises a real `error:undef` instead
    /// of signalling `ModuleNotLoaded` again -- breaking the load/retry loop and
    /// delivering the genuine undefined-function error through the process's
    /// `fail`/catch machinery.
    ///
    /// This mirrors OTP's `error_handler:undefined_function/3`, which itself
    /// raises `undef` after `code:ensure_loaded/1` fails (the trap handler is
    /// the one that decides undef, not the call site). Cleared by the dispatch
    /// loop once consumed, and by the scheduler on a successful load, so it
    /// never leaks into an unrelated later call.
    pub failed_autoload: Option<AtomIndex>,

    /// Pending higher-order BIF continuation stack (#54 chunks 4-5, #135).
    ///
    /// Entries are pushed by the interp BIF dispatch site when a HO BIF emits
    /// `BifReturn::ApplyFunCall { cont }` (after `setup_closure_entry` sets up
    /// the closure entry). The TOP (last) entry is popped by
    /// `handle_sentinel_with_pending_apply_fun` when the APPLY_FUN_RETURN_SENTINEL
    /// is hit. Outer continuations wait below the top entry, supporting nested
    /// HO BIF calls (e.g. ets:foldl inside a maps:fold closure).
    ///
    /// Mirrored on `dreamvm_process::Process.pending_apply_fun` (the scheduler
    /// installs it there for inter-slot park/wake). The interp-side copy is what
    /// `handle_sentinel_with_pending_apply_fun` reads; the scheduler-side copy is
    /// what the wake paths consult.
    ///
    /// Invariant: both copies are consistent. The interp pushes/pops its copy;
    /// the scheduler pushes/pops the process-table copy at park/wake time.
    pub pending_apply_fun: Vec<dreamvm_process::PendingApplyFun>,

    /// Stacktrace of the last caught exception.
    ///
    /// Set by `raise_exception` whenever a `try`/`catch` frame catches an
    /// exception -- AFTER the stacktrace is materialised and stored in X[2]
    /// for the catch handler.  Holds the same value as X[2] at catch time.
    ///
    /// `erlang:get_stacktrace/0` (deprecated since OTP 18, removed from the
    /// export surface in OTP 24, but still called by legacy OTP preloaded code
    /// in some paths) returns this field via the interpreter intercept so the
    /// BIF does not need to access X[2] directly (which would be overwritten
    /// by the BIF argument marshalling).
    ///
    /// OTP source: `beam_common.c::handle_error` stores `s` (the stacktrace
    /// bignum) on `c_p->ftrace`; `erlang:get_stacktrace/0` (removed OTP 24)
    /// read `c_p->ftrace` before `build_stacktrace`.  DREAM stores the already-
    /// built list rather than a raw handle, matching the value a handler would
    /// see via `__STACKTRACE__`.
    ///
    /// Initialised to `Nil` (empty list).  Never cleared after being set, so
    /// `get_stacktrace/0` returns `[]` before the first exception is caught --
    /// the same as OTP's documented behaviour (`erlang.erl`).
    pub caught_stacktrace: Term,

    /// Fast-path trace-flag cache, synced from `Process.flags.trace_flags` at slot entry.
    ///
    /// OTP keeps trace flags directly on the PCB so the no-trace check at every
    /// call site is a single field load with no table indirection.  DREAM mirrors
    /// this: at slot entry the scheduler copies `Process.flags.trace_flags` here;
    /// `maybe_emit_call_trace` checks this field first and skips the
    /// `ProcessTable::get` HashMap lookup entirely when it is zero (the
    /// overwhelmingly common case).
    ///
    /// The cache is valid for the duration of one scheduler slot.  Trace-flag
    /// mutation (via `erts_internal:trace/{3,4}`) writes to `Process.flags`; the
    /// next slot's sync picks up the change.
    ///
    /// OTP source: `erl_process.h` -- `F_TRACE_*` flags sit directly on the
    /// process control block (`Process.flags`).
    pub trace_flags: u32,

    /// Fast-path cache of `Process.flags.save_calls_depth`, synced at slot entry.
    ///
    /// `Some(N)` when call recording is enabled; `None` when disabled.
    /// The `CallExt` / `CallExtOnly` dispatch sites check this field first to
    /// decide whether to push onto the `last_calls` ring buffer.  A `None`
    /// here costs a single `Option::is_none()` check -- zero pointer dereferences
    /// into the process table.
    ///
    /// Updated by the scheduler at slot entry alongside `trace_flags`.  A change
    /// to `process_flag(save_calls, N)` takes effect on the next slot.
    pub save_calls_depth: Option<usize>,

    /// Zero-sized policy marker. No runtime cost.
    _policy: std::marker::PhantomData<P>,
}

/// Maximum nesting depth for `BifProcess::apply_fun` re-entry.
///
/// # Chunk 7 (#54) decision: keep the cap
///
/// The `#[54]` chunk 7 spec asked whether this cap was still load-bearing after
/// chunks 4-5 removed the recursive `dispatch_loop` call from the migrated HO
/// BIFs (`ets:foldl/foldr`, `maps:update_with/{3,4}`).  Investigation shows
/// it is still load-bearing for the synchronous fallback path:
///
/// `apply_fun_inner` still calls `dispatch_loop` recursively for:
///
/// - **External funs** (`fun M:F/A`): `setup_closure_entry` returns `Ok(None)`
///   for these (no label to set up asynchronously); `apply_fun_inner` drives
///   them via a recursive `dispatch_loop` call.
/// - **Any unmigrated HO BIF**: the current set is fully migrated at v0.5, but
///   future BIFs that call `process.apply_fun(...)` directly (before migration)
///   would recurse.
///
/// Removing the cap entirely would leave the external-fun path unguarded.
/// Reducing the cap below 256 would be premature: external-fun chains are rare
/// but legitimate (e.g., deeply nested `fun M:F/A` invocations in metaprogramming
/// patterns), and the release profile gives ~968 levels before stack overflow.
///
/// **Decision: keep the cap at 256.**  The migrated HO BIFs bypass it
/// (they use `setup_closure_entry` + `ApplyFunCall`, not `apply_fun_inner`),
/// so the cap no longer bounds ETS-fold or maps-update-with depth.  It does
/// still bound the synchronous external-fun and legacy-BIF paths.
///
/// # Stack budget
///
/// Each nested `apply_fun` consumes one Rust frame of `apply_fun` plus the
/// `dispatch_loop` and HO-BIF frames it drives. `dispatch_loop` is a very
/// large function, so its frame dominates. Measured cost per nested level on
/// the default ~8 MB OS thread stack (via the `apply_fun_recursion_over_cap`
/// fixture):
///
/// - release: ~8.5 KB/level  (overflows ~968 levels on 8 MB)
/// - debug:   ~88  KB/level  (overflows  ~91 levels on 8 MB)
///
/// Production runs the release profile, where 256 levels is ~2.2 MB -- about
/// 27% of an 8 MB stack, leaving generous headroom for the rest of the VM's
/// native call graph. 256 is also far beyond any realistic Phoenix
/// request-handler nesting (a handful of `Enum`/`lists` HO calls deep), so
/// legitimate code never trips the guard. The cap is deliberately set from the
/// *release* budget: the debug profile is dev-only, and a debug VM that wants
/// to exercise this path can raise its OS thread stack.
///
/// This converts a segfault into a catchable `error:system_limit`.
const APPLY_FUN_MAX_DEPTH: u32 = 256;

/// Build the `error:system_limit` exception raised when `apply_fun` nesting
/// exceeds [`APPLY_FUN_MAX_DEPTH`].
///
/// OTP raises `SYSTEM_LIMIT` (reason atom `am_system_limit`,
/// `erts/emulator/beam/beam_common.c`) on stack/heap exhaustion; DREAM mirrors
/// the reason atom so caught exceptions match C BEAM's shape.
/// Materialise a `Vec<Term>` as an Erlang proper list, head-first
/// (OTP `arg_reg` order: `[arg0, arg1, ...]`). Used by hibernate's undef
/// raise to surface the missing-MFA's args as the synthesised top frame's
/// third element.
fn vec_to_list_term(args: Vec<Term>) -> Term {
    let mut list = Term(Repr::Nil);
    for arg in args.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((arg, list))));
    }
    list
}

/// Build an OTP-faithful args list term from a register slice.
///
/// Used by `undef` raise sites to materialise the actual args at the top
/// frame rather than the integer arity, so OTP pattern-matchers that
/// destructure `[{Mod, Fun, [Args], _}|_]` see what they expect.
fn args_list_from_slice(regs: &[Term]) -> Term {
    let mut list = Term(Repr::Nil);
    for reg in regs.iter().rev() {
        list = Term(Repr::Cons(Box::new((reg.clone(), list))));
    }
    list
}

fn system_limit_exception() -> Exception {
    use std::sync::OnceLock;
    static SYSTEM_LIMIT: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = SYSTEM_LIMIT
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"system_limit").expect("system_limit is a valid atom")
        })
        .clone();
    dreamvm_error::Exception::error(Term::atom(atom))
}

/// OTP's `MAX_ARG`: the maximum number of arguments a function may take, and
/// the cap `hibernate/3` enforces on its `Args` list before raising
/// `system_limit` (`erts/emulator/beam/erl_vm.h` `MAX_ARG`,
/// `bif.c` `hibernate_3`).
const MAX_ARG: usize = 255;

/// Outcome of the `erlang:hibernate/3` argument-validation + MFA-resolution
/// step.
///
/// `hibernate/3` discards the call stack and re-enters at `Module:Function`
/// on the next message. The dispatch loop resolves the entry point eagerly
/// (it needs the resume IP at park time), so MFA validation that OTP defers to
/// the post-wake `apply/3` is performed here. The error variants mirror the
/// exact reason atoms OTP raises so caught exceptions match C BEAM.
enum HibernateSetup {
    /// Validated: discard the stack and park, resuming via the MFA.
    Ready {
        /// Resolved `Module:Function/arity` entry offset.
        entry_ip: usize,
        /// Resume module (becomes `dispatch_module`).
        module: Arc<DreamModule>,
        /// Expanded `Args` (laid into `x_regs[0..arity]`; also GC roots).
        args: Vec<Term>,
    },
    /// `Module`/`Function` not an atom, or `Args` not a proper list -> `badarg`
    /// (OTP `bif.c` `hibernate_3`: `is_not_atom` / `is_not_nil` checks).
    Badarg,
    /// `Args` longer than [`MAX_ARG`] -> `system_limit` (OTP `hibernate_3`).
    SystemLimit,
    /// `Module:Function/arity` does not resolve -> `undef`. OTP defers this to
    /// the post-wake `apply/3`, which raises `undef` for a missing export;
    /// DREAM resolves eagerly and raises the same reason now rather than
    /// parking into a context that can only crash on the next message.
    ///
    /// Carries the missing MFA so the raise can synthesise the top stack
    /// frame (BEAM-compat: OTP's apply/3 would surface
    /// `{Module, Function, Args, []}` as the top frame of the undef stack
    /// via `error_handler:undefined_function/3`).
    Undef {
        module: AtomIndex,
        function: AtomIndex,
        args: Vec<Term>,
    },
}

/// Validate and resolve an `erlang:hibernate(Module, Function, Args)` call.
///
/// Reads `x0 = Module`, `x1 = Function`, `x2 = Args` from `x_regs`, validates
/// per OTP's `hibernate_3`, and resolves `Module:Function/length(Args)` through
/// the module table. Pure: it does not mutate the process; the caller performs
/// the stack discard and register setup once a [`HibernateSetup::Ready`] is
/// returned.
fn resolve_hibernate3(
    x_regs: &[Term],
    proc_ctx: &Option<&mut ProcessBifCtx<'_>>,
) -> HibernateSetup {
    let m = &x_regs[0];
    let f = &x_regs[1];
    let a = &x_regs[2];

    let m_idx = match &m.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => return HibernateSetup::Badarg,
    };
    let f_idx = match &f.0 {
        Repr::Atom(idx) => idx.clone(),
        _ => return HibernateSetup::Badarg,
    };

    // Expand Args; an improper list is badarg, an over-long list is
    // system_limit (OTP `hibernate_3` checks arity against MAX_ARG before the
    // improper-tail check).
    let mut args: Vec<Term> = Vec::new();
    let mut cur = a;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(pair) => {
                if args.len() >= MAX_ARG {
                    return HibernateSetup::SystemLimit;
                }
                args.push(pair.0.clone());
                cur = &pair.1;
            }
            _ => return HibernateSetup::Badarg,
        }
    }
    let arity = args.len() as u32;

    // Resolve M:F/arity through the module table (the apply/3 path).
    // Helper closure: `undef_with` builds the Undef variant carrying the
    // missing MFA so the raise site can synthesise the top stack frame.
    let undef_with = |args: &[Term]| HibernateSetup::Undef {
        module: m_idx.clone(),
        function: f_idx.clone(),
        args: args.to_vec(),
    };
    let Some(ctx) = proc_ctx.as_ref() else {
        return undef_with(&args);
    };
    let Some(mt) = ctx.module_table.as_ref() else {
        return undef_with(&args);
    };
    let Some(target_mod) = mt.get(&m_idx) else {
        return undef_with(&args);
    };
    let entry_lbl = target_mod
        .functions
        .iter()
        .find(|fun| fun.name == f_idx && fun.arity == arity)
        .map(|fun| fun.entry);
    let Some(lbl) = entry_lbl else {
        return undef_with(&args);
    };
    let Some(&entry_ip) = target_mod.label_offsets.get(&lbl) else {
        return undef_with(&args);
    };

    HibernateSetup::Ready {
        entry_ip,
        module: Arc::clone(target_mod),
        args,
    }
}

/// Perform the `erlang:hibernate/3` stack discard and resume-context setup.
///
/// Mirrors OTP `erts_hibernate` (`beam_common.c`): the call stack is discarded
/// (so the resume function runs from an empty stack and the process terminates
/// when it returns -- "never returns to its caller"), the catch/try frames are
/// dropped (`c_p->catches = 0`), the expanded `Args` are laid into
/// `x_regs[0..arity]` (OTP's `arg_reg`), and execution is pointed at the
/// resolved `Module:Function/arity` entry. `dispatch_module` and the loop's
/// live `cur_module` are switched to the resume module so the next slot resumes
/// in the right instruction stream.
///
/// The heap full-sweep + shrink is NOT done here -- the heap lives on the
/// scheduler's `Process`, not on `ProcessImpl` -- so the scheduler runs it when
/// it handles [`InterpError::Hibernate`], rooting `resume_args`.
fn do_hibernate3<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    cur_module: &mut Arc<DreamModule>,
    entry_ip: usize,
    target_mod: Arc<DreamModule>,
    args: &[Term],
) {
    // Discard the call stack, locals, and catch/try frames (the OTP
    // `c_p->stop = c_p->hend - CP_SIZE; c_p->catches = 0` stack discard).
    process.call_stack.clear();
    process.y_stack.clear();
    process.y_top = 0;
    process.catch_stack.clear();
    process.module_catch_stack.clear();

    // Lay the expanded Args into X[0..arity] (OTP's `arg_reg`).
    if args.len() > process.x_regs.len() {
        process.x_regs.resize(args.len(), Term(Repr::Nil));
    }
    for (i, arg) in args.iter().enumerate() {
        process.x_regs[i] = arg.clone();
    }

    // Switch to the resume module and point at its entry. Persist
    // `dispatch_module` so the parked process resumes in the right module.
    *cur_module = Arc::clone(&target_mod);
    process.dispatch_module = Some(target_mod);
    process.ip = entry_ip;
}

/// `init:*` external-call interception.
///
/// In C BEAM `init` is the very first process: started by the runtime
/// before kernel, registered under its own atom, and serving requests like
/// `get_argument`, `get_arguments`, `script_id`, `boot/restart/stop`
/// through `init ! {self(),Req}, receive {init,Rep} -> Rep end`
/// (`erts/preloaded/src/init.erl:484`). DREAM has no init process: the
/// Rust scheduler drives boot directly, and there is no place for that
/// registered name to point at, so any call that auto-loaded `init.beam`
/// and tried to run its request loop would hang or crash on the unregistered
/// name. We intercept here at the dispatch level -- the same shape iter 13
/// used for `application_controller:set_env/4 + unset_env/3`.
///
/// `get_argument/1` is the first request the OTP boot trips on (from
/// `peer:supervision_child_spec/0`, asking whether the kernel was started
/// with `-user peer`). When the operator passed the flag on the command
/// line, `dreamvm-cli` populates `ProcessBifCtx::init_args` and the
/// answer is OTP's `{ok, [[Value, ...]]}` shape (per
/// `erts/preloaded/src/init.erl::get_argument/1`); when the flag is
/// absent, the answer is the atom `error` -- the exact shape `init.erl`
/// returns at `:391-395`. A small set of synthesised flags (`root`,
/// `mode`, `nouser`) is answered directly from the DREAM substrate
/// regardless of the command line, since the embedded boot path needs
/// them to converge.
///
/// Returns `Some(Term)` for handled `init:*` MFAs; `None` falls through to
/// the regular dispatch chain (autoload then user-module), which is what
/// happens for any sibling `init:*` we have not modelled yet.
fn dispatch_init<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    ctx: &mut ProcessBifCtx<'_>,
    func_name: &str,
    arity: u32,
) -> Option<Result<Term, Exception>> {
    let args: Vec<Term> = (0..arity as usize)
        .map(|i| process.x_regs[i].clone())
        .collect();

    let root = ctx
        .code_path
        .as_deref()
        .and_then(derive_otp_root_from_code_path);

    let ok_atom = || Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("atom"));

    match (func_name, arity) {
        // init:get_argument(Flag) -> {ok, [[Value, ...]]} | error
        ("get_argument", 1) => {
            init_get_argument_answer(&args[0], root.as_deref(), ctx.init_args).map(Ok)
        }
        // init:get_arguments() -> [{Flag, [Value, ...]}]
        ("get_arguments", 0) => Some(Ok(init_get_arguments_answer(
            root.as_deref(),
            ctx.init_args,
        ))),
        // init:get_plain_arguments() -> [string()]
        //
        // OTP: `erts/preloaded/src/init.erl:344-347`. The init process
        // returns the `Args` accumulator from `parse_boot_args/1` -- the
        // flat list of all tokens that appeared after any `-extra` flag on
        // the command line (multiple `-extra` occurrences accumulate in
        // source order; see init.erl:1673 and the docs at :115-139).
        //
        // Each element of the returned list is itself a charlist (OTP type:
        // `[char()]`), matching `bs2ss/1`'s byte-string -> string conversion
        // (`init.erl:347`: `bs2ss(request(get_plain_arguments))`).
        //
        // DREAM intercept: `InitArgs::plain_arguments` carries the tokens the
        // CLI parsed after `-extra`; when empty (no `-extra` given) we return
        // `[]` -- the same empty list OTP returns when the flag is absent
        // (`init.erl:808`, `{From, get_plain_arguments} -> From ! {init, Args}`
        // where Args is `[]` when nothing was accumulated by `parse_boot_args`).
        //
        // Without this intercept the call falls through to `init.beam`, which
        // sends `{self(), get_plain_arguments}` to the registered `init` process
        // (`init.erl:347`). DREAM has no `init` process, so the call hangs or
        // raises `noproc`. The intercept is required for `escript:start/1`,
        // rebar3, mix, and any BEAM CLI tool that reads its script path from
        // the `-extra` tail.
        ("get_plain_arguments", 0) => {
            let plain = ctx
                .init_args
                .map(|a| a.plain_arguments.as_slice())
                .unwrap_or(&[]);
            // Build [[char()]] -- a list of charlists.
            let mut list = Term(Repr::Nil);
            for s in plain.iter().rev() {
                list = Term(Repr::Cons(Box::new((charlist_from_str(s), list))));
            }
            Some(Ok(list))
        }
        // init:fetch_loaded() -> [{Mod, File}]
        ("fetch_loaded", 0) => Some(Ok(init_fetch_loaded_answer())),
        // init:code_path_choice() -> strict | relaxed
        ("code_path_choice", 0) => Some(Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"relaxed").expect("atom"),
        ))),
        // init:archive_extension() -> string() (the archive file extension,
        // canonically `"ez"`). OTP returns the value baked at emulator
        // startup; DREAM has no command-line override, so the default is
        // fine.
        ("archive_extension", 0) => {
            let mut acc = Term(Repr::Nil);
            for ch in "ez".chars().rev() {
                acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
            }
            Some(Ok(acc))
        }
        // init:notify_when_started(Pid) -> started | ok
        //
        // OTP: `erts/preloaded/src/init.erl::notify_when_started/1`.
        // Called by `peer:notify_when_started/2` on the peer node to learn
        // whether the boot sequence is already complete.  OTP's real impl
        // checks whether the `init` process has finished booting: if so it
        // returns `started`; if not it registers the caller for a
        // notification later.
        //
        // DREAM intercept: DREAM's OTP-AC boot reaches this call after
        // application:boot (or at least after the kernel supervisor is up),
        // by which point the boot *is* effectively complete for DREAM's
        // purposes. Returning `started` immediately causes peer to call
        // `notify_started/2` right away, which sends `{started, node()}`
        // to the origin control process -- the signal that makes
        // `peer:start/1` return `{ok, Pid, NodeName}`.
        ("notify_when_started", 1) => Some(Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"started").expect("started atom"),
        ))),
        // init:stop() -> ok
        // Signal a clean shutdown with exit code 0. Mirrors
        // `init.erl::stop/0` which sends `{stop, stop}` to the init
        // process; we intercept at the dispatch level and set the halt
        // request directly.
        ("stop", 0) => {
            if let Some(req) = ctx.halt_request.as_deref_mut() {
                *req = Some(0);
            }
            Some(Ok(ok_atom()))
        }
        // init:stop(Status) -> ok  |  raises badarg
        //
        // OTP spec (erts/preloaded/src/init.erl stop/1 + is_bytelist/1):
        //   - Integer >= 0  : exit with that status code.
        //   - Bytelist (list whose elements are all integers in 0..=255):
        //       write crash-dump slogan to stderr, exit 1.
        //       OTP calls `halt(Status)` which invokes ERTS_DUMP_EXIT (= 1).
        //       DREAM has no crash-dump facility; logging to stderr is the
        //       equivalent. Exit code must be 1 to match OTP (bif.c:4376 +
        //       erl_init.c:2738 -> `ERTS_EXIT_AFTER_DUMP(1)`).
        //   - Anything else : badarg.
        //       Covers atoms, binaries, tuples, and charlists with codepoints
        //       outside 0..=255. OTP's stop/1 guard checks only `is_integer`
        //       or `is_list` + `is_bytelist`; everything else hits the catch-
        //       all `stop(_) -> erlang:error(badarg)`.
        //
        // OTP source: erts/preloaded/src/init.erl stop/1, is_bytelist/1.
        ("stop", 1) => {
            let status = &args[0];
            match &status.0 {
                Repr::Int(n) if *n >= 0 => {
                    if let Some(req) = ctx.halt_request.as_deref_mut() {
                        *req = Some(*n as i32);
                    }
                    Some(Ok(ok_atom()))
                }
                Repr::Nil | Repr::Cons(_) => {
                    // List: must be a bytelist (elements all integers 0..=255).
                    // Anything else (non-integer head, value outside 0..=255,
                    // or improper tail) is badarg per init.erl::is_bytelist/1.
                    let mut slogan = String::new();
                    let mut valid = true;
                    for elem in proper_list_iter(status) {
                        match elem.0 {
                            Repr::Int(b) if (0..=255_i64).contains(&b) => {
                                // Safety: b is in 0..=255, always valid latin-1.
                                slogan.push(b as u8 as char);
                            }
                            _ => {
                                valid = false;
                                break;
                            }
                        }
                    }
                    if valid {
                        // Bytelist: log slogan to stderr, exit 1.
                        // Mirrors halt(StringSlogan) -> ERTS_DUMP_EXIT -> exit(1).
                        eprintln!("Init stopping: {slogan}");
                        if let Some(req) = ctx.halt_request.as_deref_mut() {
                            *req = Some(1);
                        }
                        Some(Ok(ok_atom()))
                    } else {
                        Some(Err(Exception::badarg_no_interner()))
                    }
                }
                _ => {
                    // Atom, binary, tuple, integer < 0, etc. -> badarg.
                    Some(Err(Exception::badarg_no_interner()))
                }
            }
        }
        // init:reboot() -> ok
        // Signal a restart. OTP calls `halt()` (exit 0) and relies on
        // the heart daemon to restart; DREAM exits with code 1 to signal
        // heart / systemd to restart. Convention: -1 sentinel means reboot.
        ("reboot", 0) => {
            if let Some(req) = ctx.halt_request.as_deref_mut() {
                *req = Some(-1); // -1 sentinel = reboot requested
            }
            Some(Ok(ok_atom()))
        }
        // init:script_id() -> {ScriptName, OtpRelease}
        //
        // OTP: `erts/preloaded/src/init.erl:400-403` (`script_id/0`).
        // In C BEAM, `request(script_id)` sends `{self(), script_id}` to
        // the `init` process and waits for `{init, Sid}`. The `Sid` comes
        // from the parsed boot script header: `{script, {Name, Vsn}, _}`,
        // so the live value is typically `{"Erlang/OTP", "29"}`.
        //
        // DREAM has no init process; the call would hang on the receive.
        // We synthesise the same `{Name, OtpRelease}` shape. Callers that
        // pattern-match on `{_, OtpRelease}` (e.g. `test_server.erl:69`)
        // get the OTP release string they need.
        //
        // OTP source: `erts/preloaded/src/init.erl:400-403`, `822-823`,
        //             `1292` (boot-script header `{script, Id, _}`).
        ("script_id", 0) => {
            let name_term = Term::atom(erly_symbols::Atom::from_utf8(b"dream").expect("atom"));
            let rel_term = charlist_from_str("29");
            Some(Ok(Term(Repr::Tuple(vec![name_term, rel_term]))))
        }
        // init:run_on_load_handlers() -> ok
        //
        // OTP: `erts/preloaded/src/init.erl:1861-1878`.
        // In C BEAM, this sends `{run_on_load, Ref}` to the
        // `init__boot__on_load_handler` process (spawned during emulator
        // startup by `start_on_load_handler_process/0`) and waits for a
        // DOWN reply.  The handler process runs any queued on_load functions
        // for modules that were loaded before code_server was up.
        //
        // DREAM has no `init__boot__on_load_handler` process.  DREAM runs
        // on_load handlers synchronously at load time via
        // `run_on_load_for_module` in the scheduler -- there is nothing
        // queued by the time `kernel:init(on_load)` calls this function.
        //
        // The intercept returns `ok` immediately.  Falling through to
        // `init.beam` would also work (the `noproc` arm of the receive
        // pattern returns `ok` when the handler process doesn't exist), but
        // an explicit intercept is cleaner and avoids the monitor/receive
        // round-trip.
        //
        // Callers: `kernel:init(on_load)` (via `kernel_sup`'s transient
        // `on_load` child) is the only boot-path caller in OTP 29.
        //
        // OTP source: `erts/preloaded/src/init.erl:1861-1878`,
        //             `lib/kernel/src/kernel.erl:233` (`init(on_load)`).
        ("run_on_load_handlers", 0) => Some(Ok(ok_atom())),
        _ => None,
    }
}

/// Derive the OTP installation root from the current code path.
///
/// Compute `net_kernel:longnames/0`'s answer from the init flags.
///
/// OTP semantics (`lib/kernel/src/net_kernel.erl::longnames/0`):
/// - Returns `true`    when the node started with `-name`  (long names).
/// - Returns `false`   when the node started with `-sname` (short names).
/// - Returns `ignored` when dist is not running (neither flag present).
///
/// DREAM has no `net_kernel` gen_server on non-distributed nodes; sending
/// a `gen_server:call` to the `net_kernel` registered name would deadlock.
/// The intercept reads the init flags directly and never touches the process
/// registry.
///
/// `peer.erl::exec/0` calls `net_kernel:longnames/0` to decide whether to
/// pass `-name` or `-sname` when spawning the peer node.  Without this
/// intercept the call falls through to `net_kernel.beam`, which immediately
/// sends to `net_kernel` (not registered), waits on a `receive`, and blocks
/// the scheduler thread.
///
/// OTP source: `lib/kernel/src/net_kernel.erl` `longnames/0`, `request/1`,
///             `retry_request_maybe/1`.
fn dispatch_net_kernel(func_name: &str, arity: u32, init_args: Option<&InitArgs>) -> Option<Term> {
    match (func_name, arity) {
        // net_kernel:longnames() -> true | false | ignored
        ("longnames", 0) => {
            let answer = match init_args {
                Some(args) if args.get("name").is_some() => b"true" as &[u8],
                Some(args) if args.get("sname").is_some() => b"false",
                _ => b"ignored",
            };
            Some(Term::atom(
                erly_symbols::Atom::from_utf8(answer).expect("static atom"),
            ))
        }
        // net_kernel:dflag_unicode_io(Pid) -> true
        //
        // OTP's `io.erl::bc_req/3` calls this to decide whether to send an
        // io_request with an explicit encoding field (true -> send as-is, e.g.
        // `{get_line, unicode, Prompt}`) or strip the encoding for backward
        // compatibility (false -> `{get_line, Prompt}`). DREAM's local
        // file_io_server processes are always unicode-capable; returning `true`
        // keeps the 3-element form intact so `file_io_server:io_request/2`
        // routes to the correct arity-3 clause instead of the arity-2
        // backward-compat clause (which only handles bare-atom requests like
        // `{setopts, Opts}` and `{get_line, Prompt}`).
        //
        // OTP source: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1` is a
        // NIF stub (`erlang:nif_error(undef)`) -- DREAM cannot run it. Returning
        // `true` is the correct answer for all local processes in a DREAM node
        // (single-tenant, always unicode). The `false` path in `bc_req` is a
        // backward-compat shim for pre-OTP-R16 nodes; it is never needed here.
        ("dflag_unicode_io", 1) => Some(Term::atom(
            erly_symbols::Atom::from_utf8(b"true").expect("static atom"),
        )),
        _ => None,
    }
}

/// OTP layouts each library as `<root>/lib/<app>-<vsn>/ebin/`; walking up
/// two levels from such an `ebin` entry yields the lib dir, and one more
/// yields the root.
///
/// Sampling the FIRST entry alone would be fragile: a `-pa /tmp/myapp/ebin`
/// override prepended by the user would derive `/tmp` as the root (wrong --
/// `/tmp` has no `lib/<app>-<vsn>` layout). Instead, scan the path for the
/// first entry whose grandparent (`<...>/lib`) is literally named `lib`;
/// that entry is necessarily inside an OTP-layout install. Returns `None`
/// when no such entry exists -- the intercept then falls back to OTP's
/// `error` shape.
///
/// Skipping the verification entry by entry keeps the answer correct even
/// when `-pa` prepends override paths that come from outside the OTP root.
fn derive_otp_root_from_code_path(code_path: &dreamvm_code_server::CodePath) -> Option<String> {
    for entry in code_path.get_path() {
        let Some(lib_dir) = entry.parent().and_then(|p| p.parent()) else {
            continue;
        };
        if lib_dir.file_name() != Some(std::ffi::OsStr::new("lib")) {
            continue;
        }
        if let Some(root) = lib_dir.parent() {
            return Some(root.to_string_lossy().into_owned());
        }
    }
    None
}

/// Compute `init:get_argument(Flag)`'s answer.
///
/// Returns `Some(atom("error"))` for an unknown atom flag (matching OTP's
/// `init.erl:391` "flag not set" return) and `None` for non-atom inputs so
/// the caller falls through to the regular module-dispatch path.
///
/// Special-cased flags:
/// - `root` -> `{ok, [[Root]]}` when the OTP root can be derived from the
///   code path; OTP's `code:do_start/0:1686` badmatches `{ok,[[Root0]]}`
///   against the result, so this must resolve cleanly for kernel boot.
/// - `user` -> checks `init_args` first (so `-user peer` from peer.erl wins);
///   falls back to `{ok, [["dreamvm_user_io"]]}` -- directs `user_sup` to
///   call `dreamvm_user_io:start/0`, which registers a lightweight io_server
///   as `user`. See Phase A in `docs/process/user-drv-remsh-investigation.md`.
///
/// `None` (fall-through) on a non-atom input mirrors OTP's behaviour
/// faithfully: in OTP, `init ! {self(), {get_argument, NotAnAtom}}` is
/// received by init's request loop but matches no clause; the caller
/// blocks forever on `receive {init, Rep}`. We can't replicate the
/// indefinite-block exactly, but autoload-then-undef is a more useful
/// signal than a silent wrong `error`.
fn init_get_argument_answer(
    flag: &Term,
    root: Option<&str>,
    init_args: Option<&InitArgs>,
) -> Option<Term> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let charlist = |s: &str| {
        let mut acc = Term(Repr::Nil);
        for ch in s.chars().rev() {
            acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
        }
        acc
    };

    let flag_name = match &flag.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        _ => return None,
    };

    // Helper: shape `{ok, [[Value]]}` -- the one-sublist-of-one-value form
    // every `init:get_argument/1` caller in OTP destructures into.
    let ok_one_value = |value: Term| {
        Term(Repr::Tuple(vec![
            atom("ok"),
            Term(Repr::Cons(Box::new((
                Term(Repr::Cons(Box::new((value, Term(Repr::Nil))))),
                Term(Repr::Nil),
            )))),
        ]))
    };

    // Helper: shape `{ok, [[]]}` -- a flag that is present but has no
    // associated value (boolean-style flags like `-nouser`, `-noshell`).
    let ok_empty_value = || {
        Term(Repr::Tuple(vec![
            atom("ok"),
            Term(Repr::Cons(Box::new((Term(Repr::Nil), Term(Repr::Nil))))),
        ]))
    };

    // Helper: shape `{ok, [[V1, V2, ...], [V1, V2, ...], ...]}` -- the
    // full OTP shape for a flag that appeared one or more times on the
    // command line. Each occurrence contributes one inner list; each
    // inner list holds that occurrence's args as charlists.
    //
    // A flag with no args (e.g. `-noshell`) maps to a single inner `[]`,
    // matching OTP's `init.erl` representation for boolean-style flags.
    let ok_occurrences = |occurrences: &[Vec<String>]| {
        let outer: Vec<Term> = occurrences
            .iter()
            .map(|values| {
                let mut inner = Term(Repr::Nil);
                for v in values.iter().rev() {
                    inner = Term(Repr::Cons(Box::new((charlist(v), inner))));
                }
                inner
            })
            .collect();
        let mut outer_term = Term(Repr::Nil);
        for inner in outer.into_iter().rev() {
            outer_term = Term(Repr::Cons(Box::new((inner, outer_term))));
        }
        Term(Repr::Tuple(vec![atom("ok"), outer_term]))
    };

    // Synthesised defaults: OTP-equivalent shapes for flags DREAM owns at the
    // substrate level. `root` and `nouser` are always substrate-driven.
    // `mode` checks init_args first so that `-mode interactive` (or `-mode
    // minimal`) from vm.args or the trailing erl_flags is reflected faithfully;
    // the default remains `embedded` when nothing was passed.
    match flag_name.as_str() {
        // {ok, [[Root]]} -- code:do_start/0:1686 badmatches this exact
        // shape, so the value must be a charlist.
        "root" => {
            return match root {
                Some(r) => Some(ok_one_value(charlist(r))),
                None => Some(atom("error")),
            };
        }
        // {ok, [["<mode>"]]} -- check init_args first; fall back to
        // `embedded`. Embedded mode skips the interactive code_server LibDir
        // walk (`code_server.erl:104-114`), giving the boot path a fast init.
        // Operators may pass `-mode interactive` (or `-mode minimal`) via
        // vm.args / trailing erl_flags; their choice should be reflected here
        // rather than silently overriding to embedded.
        "mode" => {
            if let Some(args) = init_args
                && let Some(occurrences) = args.get("mode")
                && let Some(first_occ) = occurrences.first()
                && let Some(value) = first_occ.first()
            {
                return Some(ok_one_value(charlist(value)));
            }
            return Some(ok_one_value(charlist("embedded")));
        }
        // {ok, [[]]} -- the `nouser` flag itself is still recognised so
        // that an explicit `-nouser` CLI flag works as in OTP. DREAM no
        // longer synthesises this flag at boot (see the `user` arm below).
        "nouser" => return Some(ok_empty_value()),
        // `-user <mod>` selects the user process module. peer.erl passes
        // `-user peer` so that user_sup calls peer:start/0 on the child
        // node; `peer:supervision_child_spec/0` asks `init:get_argument(user)`
        // and matches `{ok, [["peer"]]}`. We check init_args first so an
        // explicit `-user` flag always wins; fall back to `dreamvm_user_io`
        // so OTP's `user_sup:check_flags/3` finds `{user, ["dreamvm_user_io"]}`
        // and calls `dreamvm_user_io:start/0`, which registers itself as
        // `user` and enters the io_server loop.
        //
        // OTP authority: `lib/kernel/src/user_sup.erl::check_flags/3` --
        //   `{user, [User]} -> {list_to_atom(User), start, []}`.
        // Phase A of `docs/process/user-drv-remsh-investigation.md`.
        "user" => {
            if let Some(args) = init_args
                && let Some(occurrences) = args.get("user")
            {
                return Some(ok_occurrences(occurrences));
            }
            return Some(ok_one_value(charlist("dreamvm_user_io")));
        }
        _ => {}
    }

    // Real command-line flags. When the operator passed `-progname foo`,
    // `init:get_argument(progname)` answers `{ok, [["foo"]]}` -- the OTP
    // shape that Phoenix release-mode boots and feature-flag readers
    // destructure.
    if let Some(args) = init_args
        && let Some(occurrences) = args.get(&flag_name)
    {
        return Some(ok_occurrences(occurrences));
    }

    // Absent from both the synthesised set and the command-line table
    // -> OTP's "flag not set" shape (atom `error`).
    Some(atom("error"))
}

/// Compute `init:get_arguments/0`'s answer -- the full list of
/// command-line flag/value tuples, shape `[{atom(), [string()]}]`.
///
/// When the scheduler exposes a derivable OTP root via the code path,
/// the list contains `{root, [Root]}`; otherwise the list is empty.
/// `init.erl` accepts the empty list (the no-args default) but kernel-
/// configuration paths that walk the args list (e.g. erl_features's
/// feature-flag filter) get the `root` entry when it's known.
/// Dispatch `erl_prim_loader:*` requests.
///
/// OTP runs `erl_prim_loader` as a named process spawned at emulator startup;
/// every call in `erl_prim_loader.beam` is a request/reply against that
/// process. DREAM doesn't run it, so the API is intercepted at the dispatch
/// layer (same pattern as `init:*` from iter 18, `application_controller:*`
/// from B1, and `code:*` from D1b).
///
/// Returns `Some(Term)` for handled functions, `None` to fall through (the
/// regular dispatch chain then autoloads erl_prim_loader.beam and either
/// raises undef or runs the body -- only safe when DREAM has nothing useful
/// to answer; the body deadlocks on the missing named process).
///
/// Currently handled:
///
/// - `get_path/0` -> `{ok, [Charlist...]}` -- the same paths
///   `code:get_path/0` returns. `code_server.erl:104-114` (the embedded
///   Mode init path) and a few sibling boot paths read this.
///
/// - `set_primary_archive/4` -> `{ok, [EbinDirCharlist...]}` -- registers
///   the escript ZIP archive in the code path, enumerates `*/ebin/`
///   directories inside it, and returns the list.  The caller (`escript.erl`
///   / the rebar3 startup sequence) then calls `code:add_pathsa/2` with the
///   virtual paths `<archive_file>/<ebin_dir>` to make the archive's modules
///   loadable.  OTP: `erl_prim_loader.erl::prim_set_primary_archive/5`.
///
/// Future additions land here as the empirical loop surfaces them.
fn dispatch_erl_prim_loader(
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    bif_table: &dreamvm_bif_erlang::BifTable,
    func_name: &str,
    arity: u32,
) -> Option<Term> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let charlist = |s: &str| {
        let mut acc = Term(Repr::Nil);
        for ch in s.chars().rev() {
            acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
        }
        acc
    };

    // Helper: invoke a prim_file BIF, then collapse {error, _} -> atom error
    // (OTP's erl_prim_loader contract differs from prim_file's on the error
    // shape -- everywhere else the BIFs agree).
    let delegate_to_prim_file = |fn_name: &str, args: &[Term]| -> Option<Term> {
        let bif_ref = bif_table.lookup("prim_file", fn_name, args.len() as u32)?;
        match bif_table.dispatch(bif_ref, args) {
            Ok(BifReturn::Term(term)) => match &term.0 {
                Repr::Tuple(elems) if elems.len() == 2 => match &elems[0].0 {
                    Repr::Atom(a) if a.atom().as_str() == "ok" => Some(term),
                    _ => Some(atom("error")),
                },
                _ => Some(atom("error")),
            },
            Ok(BifReturn::Trap(_)) => {
                // prim_file BIFs are synchronous-only; Trap is unreachable.
                unreachable!("prim_file BIF returned Trap -- prim_file BIFs do not trap")
            }
            Ok(BifReturn::ApplyFunCall { .. }) => {
                // prim_file BIFs are synchronous-only; ApplyFunCall is unreachable.
                unreachable!(
                    "prim_file BIF returned ApplyFunCall -- prim_file BIFs are not HO BIFs"
                )
            }
            Err(_) => Some(atom("error")),
        }
    };

    match (func_name, arity) {
        ("get_path", 0) => {
            // Translate the scheduler's CodePath to OTP's `{ok, [Charlist]}`
            // shape. Empty path -> `{ok, []}` -- same shape OTP emits for an
            // unconfigured emulator.
            let dirs: Vec<Term> = ctx
                .code_path
                .as_deref()
                .map(|cp| {
                    cp.get_path()
                        .iter()
                        .map(|p| charlist(&p.to_string_lossy()))
                        .collect()
                })
                .unwrap_or_default();
            let mut list = Term(Repr::Nil);
            for d in dirs.into_iter().rev() {
                list = Term(Repr::Cons(Box::new((d, list))));
            }
            Some(Term(Repr::Tuple(vec![atom("ok"), list])))
        }
        // erl_prim_loader:read_file_info(Filename) -> {ok, FileInfo} | error
        //
        // Delegates to prim_file:read_file_info/1 for the stat work and
        // remaps the error shape (`{error, Posix}` -> bare `error`) to
        // match OTP's contract. Surfaces during code_server's code-path
        // probing -- each ebin dir is stat'd to verify existence.
        ("read_file_info", 1) => delegate_to_prim_file("read_file_info", &[args[0].clone()]),
        // erl_prim_loader:list_dir(Dir) -> {ok, [Filename]} | error
        //
        // Same delegation pattern as read_file_info.
        ("list_dir", 1) => delegate_to_prim_file("list_dir", &[args[0].clone()]),

        // erl_prim_loader:set_primary_archive(File, ArchiveBin, FileInfo, ParserFun)
        //     -> {ok, [EbinDirCharlist...]}
        //
        // OTP: `erl_prim_loader.erl::set_primary_archive/4` (line 363-373):
        //   set_primary_archive(File, ArchiveBin, FileInfo, ParserFun) ->
        //       request({set_primary_archive, File, ArchiveBin, FileInfo, ParserFun}).
        //
        // The request handler (`prim_set_primary_archive/5`, line 1075-1102) does:
        //   1. Normalise the archive path (real_path(absname(File))).
        //   2. Open the ZIP via `prim_zip:open/2`, fold over entries to find
        //      `<app>/ebin/` paths, return `{ok, EbinDirs}` where each EbinDir
        //      is a charlist like `"rebar/ebin"`.
        //
        // DREAM: the archive file is read into `ArchiveBin` by the caller
        // (step 2 of the rebar3 probe / escript:start/1); the ZIP bytes are
        // already in memory.  We register the bytes in `CodePath` (which stores
        // them alongside the archive path so `which`/`read_module_bytes` can
        // serve virtual paths of the form `<archive_path>/<in_archive_ebin>`).
        //
        // The `undefined` form (clearing the primary archive) is also handled:
        //   set_primary_archive(undefined, undefined, undefined, ParserFun)
        // returns `{ok, []}` (OTP line 369-370).
        ("set_primary_archive", 4) => {
            // Arg 0: File -- charlist path or atom `undefined`.
            let file_str = match &args[0].0 {
                Repr::Atom(a) if a.atom().as_str() == "undefined" => None,
                _ => term_to_path_string(&args[0]),
            };

            // Clear form: set_primary_archive(undefined, undefined, undefined, _).
            if file_str.is_none() {
                if let Some(cp) = ctx.code_path.as_deref_mut() {
                    cp.clear_primary_archive();
                }
                let empty_list = Term(Repr::Nil);
                return Some(Term(Repr::Tuple(vec![atom("ok"), empty_list])));
            }

            // Arg 1: ArchiveBin -- Repr::Binary carrying the zip bytes.
            let archive_bytes = match &args[1].0 {
                Repr::Binary(b) => b.clone(),
                _ => return Some(atom("error")),
            };

            let archive_path = std::path::PathBuf::from(file_str.unwrap());

            // Register in the code path so `which`/`read_module_bytes` can
            // resolve modules from virtual paths under the archive root.
            if let Some(cp) = ctx.code_path.as_deref_mut() {
                cp.set_primary_archive(archive_path, archive_bytes.clone());
                let ebin_dirs = cp.enumerate_archive_ebin_dirs();
                // Build {ok, [Charlist...]} from the ebin dir list.
                let mut list = Term(Repr::Nil);
                for dir in ebin_dirs.into_iter().rev() {
                    list = Term(Repr::Cons(Box::new((charlist(&dir), list))));
                }
                Some(Term(Repr::Tuple(vec![atom("ok"), list])))
            } else {
                // No code path configured -- still return the ebin dirs from
                // the zip so the caller can use them (e.g. in unit-test paths
                // that don't wire up a code path).
                let mut tmp = dreamvm_code_server::CodePath::new();
                tmp.set_primary_archive(
                    std::path::PathBuf::new(), // archive path not needed for enumeration only
                    archive_bytes,
                );
                let ebin_dirs = tmp.enumerate_archive_ebin_dirs();
                let mut list = Term(Repr::Nil);
                for dir in ebin_dirs.into_iter().rev() {
                    list = Term(Repr::Cons(Box::new((charlist(&dir), list))));
                }
                Some(Term(Repr::Tuple(vec![atom("ok"), list])))
            }
        }
        _ => None,
    }
}

/// Intercept a `file:Func/Arity` external call for the subset that can be
/// handled directly via `prim_file:*` BIFs without a running `file_server_2`.
///
/// With `file_server_2` running (B2 green), `file:open/2`, `file:write/2`, and
/// `file:close/1` fall through here as `None` and are handled by OTP's
/// `file.beam` via the gen_server/io_request protocol.  Only stateless,
/// whole-file operations (read_file, write_file, stat, delete, rename, etc.)
/// are intercepted -- they delegate directly to `prim_file:*` BIFs, which is
/// safe regardless of `file_server_2` state.
///
/// Returns `Some(Ok(term))` for handled MFAs; `Some(Err(exc))` for BIF errors;
/// `None` to fall through to the module table (autoloads `file.beam`, which
/// routes through `file_server_2`; loud `noproc` if not registered).
///
/// Reference: `lib/kernel/src/file.erl` + `lib/kernel/src/file_server.erl`.
fn dispatch_file_bif(
    args: &[Term],
    bif_table: &dreamvm_bif_erlang::BifTable,
    func_name: &str,
    arity: u32,
) -> Option<Result<Term, Exception>> {
    /// Invoke a `prim_file:fn_name/len(args)` BIF and return its `Ok(Term)`.
    /// Returns `Some(Err(exc))` if the BIF raises; `None` if unregistered.
    ///
    /// prim_file BIFs do not trap (synchronous-only); any `Trap` or
    /// `ApplyFunCall` return is an invariant violation.
    fn delegate(
        bif_table: &dreamvm_bif_erlang::BifTable,
        fn_name: &str,
        args: &[Term],
    ) -> Option<Result<Term, Exception>> {
        let bif_ref = bif_table.lookup("prim_file", fn_name, args.len() as u32)?;
        Some(match bif_table.dispatch(bif_ref, args) {
            Ok(BifReturn::Term(t)) => Ok(t),
            Ok(BifReturn::Trap(_)) => {
                unreachable!("prim_file BIF returned Trap -- prim_file BIFs are synchronous-only")
            }
            Ok(BifReturn::ApplyFunCall { .. }) => {
                unreachable!(
                    "prim_file BIF returned ApplyFunCall -- prim_file BIFs are not HO BIFs"
                )
            }
            Err(e) => Err(e),
        })
    }

    match (func_name, arity) {
        // -----------------------------------------------------------------------
        // Read side (already worked via prim_file:* BIFs; alias for file:* callers)
        // -----------------------------------------------------------------------
        // file:read_file(Filename) -> {ok, Binary} | {error, Posix}
        ("read_file", 1) => delegate(bif_table, "read_file", args),
        // file:read_file_info(Filename) -> {ok, #file_info{}} | {error, Posix}
        ("read_file_info", 1) => delegate(bif_table, "read_file_info", args),
        // file:read_file_info(Filename, Opts) -> {ok, #file_info{}} | {error, Posix}
        ("read_file_info", 2) => delegate(bif_table, "read_file_info", args),
        // file:read_link_info(Path) -> {ok, #file_info{}} | {error, Posix}
        ("read_link_info", 1) => delegate(bif_table, "read_link_info", args),
        // file:read_link_info(Path, Opts) -> {ok, #file_info{}} | {error, Posix}
        ("read_link_info", 2) => delegate(bif_table, "read_link_info", args),
        // file:list_dir(Dir) -> {ok, [Filename]} | {error, Posix}
        ("list_dir", 1) => delegate(bif_table, "list_dir", args),
        // file:list_dir_all(Dir) -- equivalent to list_dir at DREAM's level
        // (prim_file BIF does not skip invalid names).
        ("list_dir_all", 1) => delegate(bif_table, "list_dir", args),
        // file:get_cwd() -> {ok, Dir} | {error, Posix}
        ("get_cwd", 0) => delegate(bif_table, "get_cwd", args),
        // file:set_cwd(Dir) -> ok | {error, Posix}
        ("set_cwd", 1) => delegate(bif_table, "set_cwd", args),
        // file:read_link(Path) -> {ok, Charlist} | {error, Posix}
        ("read_link", 1) => delegate(bif_table, "read_link", args),
        // file:read_link_all(Path) -> {ok, Charlist | Binary} | {error, Posix}
        ("read_link_all", 1) => delegate(bif_table, "read_link_all", args),
        // -----------------------------------------------------------------------
        // Write side (v0.6 Chain F)
        // -----------------------------------------------------------------------
        // file:write_file(Filename, Bytes) -> ok | {error, Posix}
        ("write_file", 2) => delegate(bif_table, "write_file", args),
        // file:write_file(Filename, Bytes, Modes) -> ok | {error, Posix}
        ("write_file", 3) => delegate(bif_table, "write_file", args),
        // file:delete(Filename) -> ok | {error, Posix}
        ("delete", 1) => delegate(bif_table, "delete", args),
        // file:rename(Source, Destination) -> ok | {error, Posix}
        ("rename", 2) => delegate(bif_table, "rename", args),
        // file:make_dir(Dir) -> ok | {error, Posix}
        ("make_dir", 1) => delegate(bif_table, "make_dir", args),
        // file:del_dir(Dir) -> ok | {error, Posix}
        ("del_dir", 1) => delegate(bif_table, "del_dir", args),
        // file:make_link(Existing, New) -> ok | {error, Posix}
        ("make_link", 2) => delegate(bif_table, "make_link", args),
        // file:make_symlink(Existing, New) -> ok | {error, Posix}
        ("make_symlink", 2) => delegate(bif_table, "make_symlink", args),
        // file:open/2, file:write/2, file:close/1 -- fall through to OTP's file.beam.
        //
        // B3 (file_server_2 green): file:open/2 routes through file_server_2 ->
        // file_io_server:start_link/3 and returns {ok, IoPid} -- a live Pid, not
        // a prim_file #file_descriptor{} resource. Removing the prim_file intercept
        // for open/2, write/2, and close/1 lets file.erl route through the gen_server
        // protocol. file:close(Pid) sends {file_request,...,close} to file_io_server;
        // file:write(Pid, Data) sends {io_request,...,{put_chars,latin1,Data}}.
        //
        // OTP source: lib/kernel/src/file.erl::open/2 (non-raw/non-ram path ->
        // gen_server:call(file_server_2, {open, Name, ModeList})).
        //
        // file:copy(Source, Destination) -> {ok, BytesCopied} | {error, Reason}
        //
        // Implemented via prim_file:read_file/1 + prim_file:write_file/2 for
        // the filename-to-filename case (the only shape used by ct_logs:logger/4
        // when copying CSS/JS priv files). Fd-to-Fd copies are unsupported
        // (rare; would require sequential read/write loops on open handles).
        //
        // OTP source: file.erl:1970-1971 (copy/2 -> copy_int/3),
        //             file.erl:2028-2060 (copy_int filenames branch).
        ("copy", 2) => {
            let source = &args[0];
            let dest = &args[1];
            let atom =
                |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
            // Read the source file as a binary.
            let bytes = match delegate(bif_table, "read_file", std::slice::from_ref(source)) {
                Some(Ok(t)) => match t.0 {
                    Repr::Tuple(ref elems) if elems.len() == 2 => match &elems[0].0 {
                        Repr::Atom(a) if a.atom().as_str() == "ok" => match &elems[1].0 {
                            Repr::Binary(b) => b.clone(),
                            _ => {
                                return Some(Ok(Term(Repr::Tuple(vec![
                                    atom("error"),
                                    atom("badarg"),
                                ]))));
                            }
                        },
                        Repr::Atom(a) if a.atom().as_str() == "error" => {
                            return Some(Ok(t.clone()));
                        }
                        _ => {
                            return Some(Ok(Term(Repr::Tuple(vec![
                                atom("error"),
                                atom("badarg"),
                            ]))));
                        }
                    },
                    _ => return Some(Ok(Term(Repr::Tuple(vec![atom("error"), atom("badarg")])))),
                },
                Some(Err(e)) => return Some(Err(e)),
                None => return Some(Ok(Term(Repr::Tuple(vec![atom("error"), atom("undef")])))),
            };
            let byte_count = bytes.len() as i64;
            // Write bytes to destination via prim_file:write_file/2.
            let write_args = vec![dest.clone(), Term(Repr::Binary(bytes))];
            match delegate(bif_table, "write_file", &write_args) {
                Some(Ok(t)) => match &t.0 {
                    Repr::Atom(a) if a.atom().as_str() == "ok" => {
                        Some(Ok(Term(Repr::Tuple(vec![
                            atom("ok"),
                            Term::from(byte_count),
                        ]))))
                    }
                    _ => Some(Ok(t.clone())),
                },
                Some(Err(e)) => Some(Err(e)),
                None => Some(Ok(Term(Repr::Tuple(vec![atom("error"), atom("undef")])))),
            }
        }
        // file:copy(Source, Destination, ByteCount) -> {ok, BytesCopied} | {error, Reason}
        //
        // When ByteCount is the atom `infinity`, delegate to the /2 implementation.
        // Integer byte limits are unsupported (returns {error, unsupported}).
        ("copy", 3) => {
            let atom =
                |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
            match &args[2].0 {
                Repr::Atom(a) if a.atom().as_str() == "infinity" => {
                    // Delegate to the /2 path using only Source and Dest.
                    let args2 = vec![args[0].clone(), args[1].clone()];
                    // Re-enter the match -- but we can just call delegate_copy here inline.
                    let source = &args[0];
                    let dest = &args[1];
                    let bytes = match delegate(bif_table, "read_file", std::slice::from_ref(source))
                    {
                        Some(Ok(t)) => match t.0 {
                            Repr::Tuple(ref elems) if elems.len() == 2 => match &elems[0].0 {
                                Repr::Atom(a) if a.atom().as_str() == "ok" => match &elems[1].0 {
                                    Repr::Binary(b) => b.clone(),
                                    _ => {
                                        return Some(Ok(Term(Repr::Tuple(vec![
                                            atom("error"),
                                            atom("badarg"),
                                        ]))));
                                    }
                                },
                                Repr::Atom(a) if a.atom().as_str() == "error" => {
                                    return Some(Ok(t.clone()));
                                }
                                _ => {
                                    return Some(Ok(Term(Repr::Tuple(vec![
                                        atom("error"),
                                        atom("badarg"),
                                    ]))));
                                }
                            },
                            _ => {
                                return Some(Ok(Term(Repr::Tuple(vec![
                                    atom("error"),
                                    atom("badarg"),
                                ]))));
                            }
                        },
                        Some(Err(e)) => return Some(Err(e)),
                        None => {
                            return Some(Ok(Term(Repr::Tuple(vec![atom("error"), atom("undef")]))));
                        }
                    };
                    let _ = args2; // suppress unused warning
                    let byte_count = bytes.len() as i64;
                    let write_args = vec![dest.clone(), Term(Repr::Binary(bytes))];
                    match delegate(bif_table, "write_file", &write_args) {
                        Some(Ok(t)) => match &t.0 {
                            Repr::Atom(a) if a.atom().as_str() == "ok" => {
                                Some(Ok(Term(Repr::Tuple(vec![
                                    atom("ok"),
                                    Term::from(byte_count),
                                ]))))
                            }
                            _ => Some(Ok(t.clone())),
                        },
                        Some(Err(e)) => Some(Err(e)),
                        None => Some(Ok(Term(Repr::Tuple(vec![atom("error"), atom("undef")])))),
                    }
                }
                _ => {
                    // Integer ByteCount: unsupported in this minimal implementation.
                    Some(Ok(Term(Repr::Tuple(vec![
                        atom("error"),
                        atom("unsupported"),
                    ]))))
                }
            }
        }
        // Everything else: fall through. Unknown file:* calls autoload file.beam
        // and attempt the gen_server protocol, raising loudly if file_server_2
        // is not registered.
        _ => None,
    }
}

/// Compute `init:fetch_loaded/0`'s answer -- the list of loaded modules in
/// the OTP shape `[{Mod, File}]`.
///
/// `code_server.erl:100-102` uses this only to populate its `?moddb` ETS
/// table; once populated, `code_server` queries it via `is_loaded(Mod)` to
/// short-circuit `code:ensure_loaded`. DREAM autoloads on demand through
/// its own code-server registry, so the `moddb` is a redundant cache.
/// Returning `[]` keeps `moddb` empty and `is_loaded/1` returning `false`
/// for every module -- which is correct: every code:* path
/// will then fall through to DREAM's autoload, matching the v0.5
/// "code:ensure_loaded routes through CodeServer" semantics.
///
/// A meaningful list becomes interesting once code:ensure_loaded honours
/// the moddb cache (v0.6+ hot-code-loading optimisation).
fn init_fetch_loaded_answer() -> Term {
    Term(Repr::Nil)
}

fn init_get_arguments_answer(root: Option<&str>, init_args: Option<&InitArgs>) -> Term {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let charlist = |s: &str| {
        let mut acc = Term(Repr::Nil);
        for ch in s.chars().rev() {
            acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
        }
        acc
    };
    let singleton_charlist = |s: &str| Term(Repr::Cons(Box::new((charlist(s), Term(Repr::Nil)))));

    // Match `init:get_argument/1`'s answer: `root -> [<otp_root>]` when the
    // OTP root is derivable. `mode` uses the init_args value when present,
    // defaulting to `embedded`. `user` directs user_sup at dreamvm_user_io.
    //
    // A caller walking `init:get_arguments/0` must see the same keys as
    // `init:get_argument/1`, or pattern-match shape diverges.
    //
    // `user -> ["dreamvm_user_io"]` -- OTP's user_sup:check_flags/3 sees
    // `{user, ["dreamvm_user_io"]}` and calls `dreamvm_user_io:start/0`,
    // which registers itself as `user` and enters the io_server receive
    // loop. This replaces the previous `{nouser, []}` synthesis that made
    // user_sup:init/1 return `ignore` and left `user` unregistered.
    //
    // If the operator passed an explicit `-user <mod>` flag, that wins
    // over the synthesised default (skipped in the loop below).
    // Phase A of `docs/process/user-drv-remsh-investigation.md`.
    let mut entries: Vec<Term> = Vec::new();
    if let Some(r) = root {
        entries.push(Term(Repr::Tuple(vec![atom("root"), singleton_charlist(r)])));
    }
    let mode_value = init_args
        .and_then(|a| a.get("mode"))
        .and_then(|occs| occs.first())
        .and_then(|vals| vals.first())
        .map(String::as_str)
        .unwrap_or("embedded");
    entries.push(Term(Repr::Tuple(vec![
        atom("mode"),
        singleton_charlist(mode_value),
    ])));
    // Synthesise `user -> ["dreamvm_user_io"]` only when the operator did
    // not pass an explicit `-user` flag (an explicit flag is appended from
    // init_args in the loop below, which already wins by position in
    // check_flags/3's left-to-right scan).
    let explicit_user = init_args
        .and_then(|a| a.get("user"))
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !explicit_user {
        entries.push(Term(Repr::Tuple(vec![
            atom("user"),
            singleton_charlist("dreamvm_user_io"),
        ])));
    }

    // Append every command-line flag the operator passed. OTP's
    // `init:get_arguments/0` flattens multi-occurrence flags into the
    // same shape `{Flag, [Value]}` per occurrence -- one tuple per
    // command-line appearance, so a caller walking the list sees each
    // -pa entry as its own `{pa, [Dir]}`. We skip `root`, `mode`, and
    // `user` since those are already in the synthesised entries above.
    if let Some(args) = init_args {
        for (name, occurrences) in &args.flags {
            if matches!(name.as_str(), "root" | "mode" | "user") {
                continue;
            }
            let flag_atom = atom(name);
            for values in occurrences {
                let mut value_list = Term(Repr::Nil);
                for v in values.iter().rev() {
                    value_list = Term(Repr::Cons(Box::new((charlist(v), value_list))));
                }
                entries.push(Term(Repr::Tuple(vec![flag_atom.clone(), value_list])));
            }
        }
    }

    let mut list = Term(Repr::Nil);
    for entry in entries.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((entry, list))));
    }
    list
}

fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term(Repr::Nil);
    for ch in s.chars().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
    }
    acc
}

/// Native implementation of `file:consult/1`.
///
/// `file.erl:consult/1` opens the file via `file:open/1` (local call within
/// `file.erl`) then pipes it through `io:read/3`, both of which route through
/// `file_server_2`. This native intercept bypasses that path: it reads the
/// file bytes directly with `prim_file:read_file/1` and parses Erlang terms
/// from the bytes using `erly_erl_term::parse_terms`.
///
/// ## Return value
///
/// - `{ok, [Term, ...]}` on success.
/// - `{error, enoent}` when the file does not exist.
/// - `{error, {parse_error, Reason}}` when the file exists but parsing fails.
/// - `{error, Reason}` for other prim_file I/O errors (propagated verbatim).
///
/// ## OTP source
///
/// `lib/kernel/src/file.erl:2272-2283` -- `consult/1` + `consult_stream/1`.
fn dispatch_file_consult(
    filename_arg: &Term,
    bif_table: &dreamvm_bif_erlang::BifTable,
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    // Read the file bytes via prim_file:read_file/1.
    // prim_file BIFs are synchronous and do not trap.
    let read_result = bif_table
        .lookup("prim_file", "read_file", 1)
        .and_then(|bif_ref| {
            match bif_table.dispatch(bif_ref, std::slice::from_ref(filename_arg)) {
                Ok(BifReturn::Term(t)) => Some(t),
                _ => None,
            }
        });

    let bytes = match read_result {
        None => {
            // prim_file:read_file not registered -- fall back to {error, enoent}.
            return Ok(Term(Repr::Tuple(vec![atom("error"), atom("enoent")])));
        }
        Some(t) => match &t.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) if a.atom().as_str() == "ok" => {
                        // {ok, Binary} -- extract the binary bytes.
                        match &elems[1].0 {
                            Repr::Binary(b) => b.clone(),
                            _ => return Ok(Term(Repr::Tuple(vec![atom("error"), atom("badarg")]))),
                        }
                    }
                    Repr::Atom(a) if a.atom().as_str() == "error" => {
                        // {error, Reason} -- propagate the reason verbatim.
                        return Ok(t.clone());
                    }
                    _ => return Ok(Term(Repr::Tuple(vec![atom("error"), atom("badarg")]))),
                }
            }
            _ => return Ok(Term(Repr::Tuple(vec![atom("error"), atom("badarg")]))),
        },
    };

    // Parse the Erlang terms from the file bytes using erly_erl_term.
    // This covers the `file:consult/1` surface: atoms, integers, floats,
    // strings, char literals, tuples, lists, maps, binaries. Variables and
    // expressions are rejected with a parse error.
    let etf_terms = match erly_erl_term::parse_terms(&bytes) {
        Ok(terms) => terms,
        Err(e) => {
            // {error, {parse_error, Reason}} -- mirrors file.erl's
            // {error, {Line, Mod, Term}} for parse failures.
            let reason = charlist_from_str(&format!("{e}"));
            let detail = Term(Repr::Tuple(vec![atom("parse_error"), reason]));
            return Ok(Term(Repr::Tuple(vec![atom("error"), detail])));
        }
    };

    // Convert erly_etf::Term values to dreamvm_term::Term.
    let mut dream_terms: Vec<Term> = Vec::with_capacity(etf_terms.len());
    for etf in &etf_terms {
        match dreamvm_etf::etf_to_dream(etf, atom_table) {
            Ok(t) => dream_terms.push(t),
            Err(e) => {
                let reason = charlist_from_str(&format!("{e}"));
                let detail = Term(Repr::Tuple(vec![atom("parse_error"), reason]));
                return Ok(Term(Repr::Tuple(vec![atom("error"), detail])));
            }
        }
    }

    // Build the result list in OTP order: [{ok, [T1, T2, ...]}.
    let mut list = Term(Repr::Nil);
    for t in dream_terms.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((t, list))));
    }
    Ok(Term(Repr::Tuple(vec![atom("ok"), list])))
}

/// Read an Erlang string/charlist OR atom argument into a Rust `String`.
/// `code:add_path/1` accepts a directory string; `code:which/1`,
/// `code:lib_dir/1`, `code:priv_dir/1` accept atoms (module/app names).
fn term_to_path_string(term: &Term) -> Option<String> {
    match &term.0 {
        Repr::Atom(a) => Some(a.atom().as_str().to_owned()),
        Repr::Nil | Repr::Cons(_) => term_to_string(term),
        _ => None,
    }
}

/// Intercept a `code:Func/Arity` external call and route it into the
/// scheduler-owned [`dreamvm_code_server::CodeServer`] + `CodePath` in `ctx`
/// (D1b). Returns `Some(Ok(term))` / `Some(Err(exc))` when the MFA is one we
/// handle; `None` when `code` is not configured or the function is unrecognised
/// (the dispatch loop then falls through -- which, for an unrecognised `code:*`,
/// raises `undef` via the auto-load hook attempting and failing to find
/// `code.beam`, the OTP-faithful "unknown function" outcome).
///
/// OTP runs `code` as the `code_server` gen_server (`lib/kernel/src/code.erl`
/// delegates to `code_server.erl`); DREAM serves the same API natively over the
/// one registry the implicit auto-load hook also uses. Loads land in the
/// `CodeServer` AND are spliced into the running slot's `ctx.module_table`
/// snapshot eagerly (the `ensure_loaded` / `load_file` arms call
/// [`splice_module_table`] on success so a same-slot `apply` / `CallExt`
/// targeting the freshly-loaded module dispatches without an extra
/// auto-load roundtrip). `Scheduler::module_table` is mirrored
/// asynchronously by the auto-load hook on the *next* cross-slot first
/// touch (or by `drain_spawn_intents`'s `CodeServer` fallback for a
/// same-slot spawn intent); the `CodeServer` registry remains the
/// authoritative store either way.
fn dispatch_code_bif<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    ctx: &mut ProcessBifCtx<'_>,
    func_name: &str,
    arity: u32,
    bif_resolver: &impl dreamvm_ir::BifResolver,
) -> Option<Result<Term, Exception>> {
    // Both halves must be present for any `code:*` interception.
    if ctx.code_server.is_none() || ctx.code_path.is_none() {
        return None;
    }

    let args: Vec<Term> = (0..arity as usize)
        .map(|i| process.x_regs[i].clone())
        .collect();
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let tuple = |elems: Vec<Term>| Term(Repr::Tuple(elems));

    // The module-name argument as an `erly_symbols::Atom` (for ensure_loaded /
    // which / load_file). Returns the badarg outcome for a non-atom.
    let module_atom = |t: &Term| -> Option<erly_symbols::Atom> {
        match &t.0 {
            Repr::Atom(a) => Some(a.atom().clone()),
            _ => None,
        }
    };

    match (func_name, arity) {
        // code:ensure_loaded(Module) -> {module, Module} | {error, Reason}
        // OTP: lib/kernel/src/code.erl ensure_loaded/1 -> code_server.
        ("ensure_loaded", 1) | ("load_file", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let atom_table = ctx.atom_table;
            let server = ctx.code_server.as_deref_mut().unwrap();
            let path = ctx.code_path.as_deref().unwrap();
            // code:load_file/1 forces a (re)load even if already loaded; but the
            // common boot path is ensure_loaded, and a forced reload that lands
            // an unpurged third generation is a `not_purged` error. For D1b the
            // boot path only needs first-load semantics, which ensure_loaded
            // provides for both (it short-circuits when already loaded). The
            // distinction (load_file always reloads) is deferred until a hot
            // reload path drives it through the BIF rather than the cluster 2PC.
            let lower = |repr: &dreamvm_loader::ModuleRepr| {
                dreamvm_ir::lower(repr, &AtomTableLowerer(atom_table), bif_resolver)
            };
            match server.ensure_loaded(&m, path, lower) {
                Ok(_) => {
                    // Mirror the freshly-loaded module into:
                    //   (a) `ctx.module_table` -- so same-slot dispatch
                    //       (CallExt / apply/3) resolves the target without
                    //       waiting for the auto-load hook;
                    //   (b) `ctx.loaded_modules` -- so the scheduler can
                    //       drain it into `Scheduler::module_table` at slot
                    //       end (the next slot's `ctx` is cloned from there,
                    //       so without this drain a cross-slot first-touch
                    //       would still miss and trigger an extra auto-load
                    //       roundtrip).
                    if let Some(dm) = ctx.code_server.as_deref().unwrap().lookup_current(&m) {
                        splice_and_track_loaded(ctx, dm);
                    }
                    Some(Ok(tuple(vec![atom("module"), args[0].clone()])))
                }
                Err(dreamvm_code_server::CodeServerError::NoFile(_)) => {
                    Some(Ok(tuple(vec![atom("error"), atom("nofile")])))
                }
                Err(_) => Some(Ok(tuple(vec![atom("error"), atom("badfile")]))),
            }
        }
        // code:ensure_modules_loaded([Module]) -> ok | {error, [{Module, What}]}
        //
        // OTP: lib/kernel/src/code.erl:1319-1347.
        // Semantics: already-loaded modules are skipped; unloaded ones are
        // loaded via the same ensure_loaded path. Returns `ok` when all
        // succeed; `{error, [{Mod, nofile | badfile}]}` listing every failure.
        // `What` is `nofile` when not found on the code path, `badfile` for
        // any other load error (parse / format / on_load_failure, etc.).
        //
        // Non-atom list elements or a non-list argument raise `badarg` -- same
        // as OTP `prepare_ensure/2` raising `error(function_clause, ...)`.
        //
        // io_lib:format/2 calls this on every invocation (io_lib.erl:465) to
        // check that io_lib_format, io_lib_pretty, string, and unicode are
        // loaded.  Without this intercept those calls fall through to
        // code.beam, which tries to contact the code_server gen_server (not
        // running in DREAM's single-shot path) and raises `undef`.
        ("ensure_modules_loaded", 1) => {
            // Validate: must be a proper list of atoms.  Walk the list once to
            // collect module names; reject any non-atom element or improper tail.
            let mut modules: Vec<erly_symbols::Atom> = Vec::new();
            {
                let mut cur = &args[0];
                loop {
                    match &cur.0 {
                        Repr::Nil => break,
                        Repr::Cons(pair) => {
                            match &pair.0.0 {
                                Repr::Atom(a) => modules.push(a.atom().clone()),
                                _ => return Some(Err(Exception::badarg_no_interner())),
                            }
                            cur = &pair.1;
                        }
                        _ => return Some(Err(Exception::badarg_no_interner())),
                    }
                }
            }

            let atom_table = ctx.atom_table;

            let mut errors: Vec<Term> = Vec::new();
            for m in &modules {
                // Skip modules that are already in the code server -- same as
                // OTP's `erlang:module_loaded(M)` check in `prepare_ensure/2`.
                {
                    let server = ctx.code_server.as_deref().unwrap();
                    if server.is_loaded(m) {
                        continue;
                    }
                }
                // `ensure_loaded` takes FnOnce, so create a fresh closure per
                // iteration rather than trying to reuse one.
                let lower = |repr: &dreamvm_loader::ModuleRepr| {
                    dreamvm_ir::lower(repr, &AtomTableLowerer(atom_table), bif_resolver)
                };
                let server = ctx.code_server.as_deref_mut().unwrap();
                let path = ctx.code_path.as_deref().unwrap();
                match server.ensure_loaded(m, path, lower) {
                    Ok(_) => {
                        if let Some(dm) = ctx.code_server.as_deref().unwrap().lookup_current(m) {
                            splice_and_track_loaded(ctx, dm);
                        }
                    }
                    Err(dreamvm_code_server::CodeServerError::NoFile(_)) => {
                        let mod_term = Term::atom(m.clone());
                        errors.push(Term(Repr::Tuple(vec![mod_term, atom("nofile")])));
                    }
                    Err(_) => {
                        let mod_term = Term::atom(m.clone());
                        errors.push(Term(Repr::Tuple(vec![mod_term, atom("badfile")])));
                    }
                }
            }

            if errors.is_empty() {
                Some(Ok(atom("ok")))
            } else {
                // Build the error list: [{Mod, What}] as a proper Erlang list.
                let mut err_list = Term(Repr::Nil);
                for e in errors.into_iter().rev() {
                    err_list = Term(Repr::Cons(Box::new((e, err_list))));
                }
                Some(Ok(tuple(vec![atom("error"), err_list])))
            }
        }
        // code:which(Module) -> Filename | non_existing
        // OTP: code.erl which/1 -> where_is_file. A loaded module resolves to
        // its (recorded) path; we resolve on the path the same way.
        ("which", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let path = ctx.code_path.as_deref().unwrap();
            match path.which(&m) {
                Some(p) => Some(Ok(charlist_from_str(&p.to_string_lossy()))),
                None => Some(Ok(atom("non_existing"))),
            }
        }
        // code:where_is_file(Filename) -> Absname | non_existing
        // OTP: code.erl where_is_file/1 -- resolve an arbitrary filename (e.g.
        // "foo.app") on the path, first match wins. This is the primitive
        // `application:load/1` uses to locate an app's `.app` resource before
        // `file:consult`ing it, so it is on the daemon release-boot path.
        ("where_is_file", 1) => {
            let Some(filename) = term_to_path_string(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let path = ctx.code_path.as_deref().unwrap();
            match path.where_is_file(&filename) {
                Some(p) => Some(Ok(charlist_from_str(&p.to_string_lossy()))),
                None => Some(Ok(atom("non_existing"))),
            }
        }
        // code:is_loaded(Module) -> {file, Loaded} | false
        // OTP: code.erl is_loaded/1 -> code_server:is_loaded/1.
        // `Loaded` is:
        //   - the absolute path string if loaded from disk via ensure_loaded
        //   - `preloaded` for modules with no filesystem source (load_binary,
        //     boot preLoaded modules, modules without a recorded path)
        //   - `false` if not loaded
        // OTP source: lib/kernel/src/code.erl:745-756, code_server.erl:75-80.
        ("is_loaded", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let server = ctx.code_server.as_deref().unwrap();
            if server.is_loaded(&m) {
                // Return the recorded source path if available; fall back to
                // `preloaded` for in-memory-only modules (load_binary, boot
                // preLoaded modules, or modules without a recorded path).
                let loaded = match server.source_path(&m) {
                    Some(p) => charlist_from_str(&p.to_string_lossy()),
                    None => atom("preloaded"),
                };
                Some(Ok(tuple(vec![atom("file"), loaded])))
            } else {
                Some(Ok(atom("false")))
            }
        }
        // code:get_path() -> [Dir]
        ("get_path", 0) => {
            let path = ctx.code_path.as_deref().unwrap();
            let dirs: Vec<Term> = path
                .get_path()
                .iter()
                .map(|d| charlist_from_str(&d.to_string_lossy()))
                .collect();
            let mut acc = Term(Repr::Nil);
            for d in dirs.into_iter().rev() {
                acc = Term(Repr::Cons(Box::new((d, acc))));
            }
            Some(Ok(acc))
        }
        // code:add_path/1 / add_patha/1 (prepend); add_pathz/1 (append).
        // OTP: code.erl add_path/1 == add_pathz/1; all return `true | {error,_}`.
        ("add_path", 1) | ("add_pathz", 1) | ("add_patha", 1) => {
            let Some(dir) = term_to_path_string(&args[0]) else {
                return Some(Ok(tuple(vec![atom("error"), atom("bad_directory")])));
            };
            let path = ctx.code_path.as_deref_mut().unwrap();
            if func_name == "add_patha" {
                path.add_patha(dir);
            } else {
                path.add_pathz(dir);
            }
            Some(Ok(atom("true")))
        }
        // code:add_paths/1 / add_pathsz/1 / add_pathsa/1 -> ok
        // code:add_pathsa/2 (OTP 27+: second arg is `cache` flag, ignored here)
        ("add_paths", 1) | ("add_pathsz", 1) | ("add_pathsa", 1) | ("add_pathsa", 2) => {
            let dirs: Vec<std::path::PathBuf> = proper_list_iter(&args[0])
                .filter_map(|d| term_to_path_string(&d))
                .map(std::path::PathBuf::from)
                .collect();
            let path = ctx.code_path.as_deref_mut().unwrap();
            if func_name == "add_pathsa" {
                // Prepend each, preserving order: insert in reverse.
                for d in dirs.into_iter().rev() {
                    path.add_patha(d);
                }
            } else {
                path.add_paths(dirs);
            }
            Some(Ok(atom("ok")))
        }
        // code:load_abs(Filename) -> {module, Module} | {error, Reason}
        //
        // OTP: loads a module from the given absolute (or relative-to-cwd)
        // filename. `Filename` must NOT include the `.beam` suffix -- it is
        // appended internally. The module name in the binary must match the
        // basename of `Filename` (after stripping `.beam`).
        //
        // OTP source: `lib/kernel/src/code.erl::load_abs/1` ->
        // `code_server.erl::do_load_binary` after reading the file with
        // `erl_prim_loader`. Reasons: `nofile`, `badfile`, `not_purged`,
        // `on_load_failure`, `sticky_directory`.
        //
        // DREAM: read the file from disk, parse the .beam, verify the module
        // name matches the filename basename, then run the same lower-and-load
        // path as `load_binary/3`. `on_load_failure` and `sticky_directory`
        // are not yet relevant at v0.6 (no sticky dir tracking; on_load is
        // executed by the scheduler hook on first dispatch, not at load time).
        ("load_abs", 1) => {
            let Some(filename) = term_to_path_string(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let base = std::path::PathBuf::from(&filename);
            let beam_path = if base.extension().and_then(|s| s.to_str()) == Some("beam") {
                base.clone()
            } else {
                let mut p = base.clone();
                let new_name = match p.file_name() {
                    Some(n) => format!("{}.beam", n.to_string_lossy()),
                    None => return Some(Err(Exception::badarg_no_interner())),
                };
                p.set_file_name(new_name);
                p
            };
            let module_basename = match beam_path.file_stem() {
                Some(s) => s.to_string_lossy().to_string(),
                None => return Some(Err(Exception::badarg_no_interner())),
            };
            let module_atom_val = match erly_symbols::Atom::from_utf8(module_basename.as_bytes()) {
                Ok(a) => a,
                Err(_) => return Some(Err(Exception::badarg_no_interner())),
            };
            let beam_bytes = match std::fs::read(&beam_path) {
                Ok(b) => b,
                Err(_) => return Some(Ok(tuple(vec![atom("error"), atom("nofile")]))),
            };
            let repr = match dreamvm_loader::parse_beam(&beam_bytes) {
                Ok(r) => r,
                Err(_) => return Some(Ok(tuple(vec![atom("error"), atom("badfile")]))),
            };
            if repr.name.as_str() != module_atom_val.as_str() {
                return Some(Ok(tuple(vec![atom("error"), atom("badfile")])));
            }
            let atom_table = ctx.atom_table;
            let lower = |r: &dreamvm_loader::ModuleRepr| {
                dreamvm_ir::lower(r, &AtomTableLowerer(atom_table), bif_resolver)
            };
            let dream_module = match lower(&repr) {
                Ok(dm) => dm,
                Err(_) => return Some(Ok(tuple(vec![atom("error"), atom("badfile")]))),
            };
            let server = ctx.code_server.as_deref_mut().unwrap();
            if server.load_module(std::sync::Arc::new(dream_module), std::sync::Arc::new(repr))
                == dreamvm_code_server::LoadResult::NotPurged
            {
                return Some(Ok(tuple(vec![atom("error"), atom("not_purged")])));
            }
            if let Some(dm) = server.lookup_current(&module_atom_val) {
                splice_and_track_loaded(ctx, dm);
            }
            Some(Ok(tuple(vec![atom("module"), Term::atom(module_atom_val)])))
        }

        // code:replace_path(Name, Dir) -> true | {error, bad_name | bad_directory | _}
        //
        // OTP: replace the directory of application `Name` in the path with
        // `Dir`. The new directory's basename must (when stripped of any
        // version suffix) equal `Name`, and `Dir` must exist. If no entry
        // matches `Name`, append the new directory.
        //
        // OTP source: `lib/kernel/src/code_server.erl::replace_path/6` +
        // `check_pars/2` + `get_name/1`.
        ("replace_path", 2) => {
            let Some(name_atom) = module_atom(&args[0]) else {
                return Some(Ok(tuple(vec![atom("error"), atom("bad_name")])));
            };
            let Some(dir_str) = term_to_path_string(&args[1]) else {
                return Some(Ok(tuple(vec![atom("error"), atom("bad_directory")])));
            };
            let dir = std::path::PathBuf::from(&dir_str);
            // OTP `check_pars`: the new dir's app-name (from its basename) must
            // match `Name`.
            let dir_app_name: String = {
                let basename = dir.file_name().map(|s| s.to_string_lossy().to_string());
                let raw = match basename.as_deref() {
                    Some("ebin") => dir
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                raw.split_once('-')
                    .map(|(prefix, _)| prefix.to_string())
                    .unwrap_or(raw)
            };
            if dir_app_name != name_atom.as_str() {
                return Some(Ok(tuple(vec![atom("error"), atom("bad_name")])));
            }
            if !dir.is_dir() {
                return Some(Ok(tuple(vec![atom("error"), atom("bad_directory")])));
            }
            let path = ctx.code_path.as_deref_mut().unwrap();
            path.replace_path(name_atom.as_str(), dir);
            Some(Ok(atom("true")))
        }

        // code:lib_dir(App) -> Dir | {error, bad_name}
        // Resolve via the app's ebin on the path: <App>/ebin -> strip /ebin.
        // OTP returns the application's lib directory (the parent of ebin).
        ("lib_dir", 1) => Some(Ok(lib_dir_outcome(ctx, &args[0], None))),
        // code:lib_dir(App, SubDir) -> Dir/SubDir | {error, bad_name}
        ("lib_dir", 2) => {
            let sub = term_to_path_string(&args[1]);
            Some(Ok(lib_dir_outcome(ctx, &args[0], sub.as_deref())))
        }
        // code:priv_dir(App) -> Dir/priv | {error, bad_name}
        ("priv_dir", 1) => Some(Ok(lib_dir_outcome(ctx, &args[0], Some("priv")))),

        // code:root_dir/0 -> Filename (charlist)
        //
        // OTP: `code_server.erl::do_dir(Root, root_dir, _) -> Root`.
        // Returns the OTP/DREAM installation root directory. For DREAM, we:
        //   1. Check `$DREAM_ROOT` env var (explicit deployment override).
        //   2. Derive from the code path (same heuristic `init:get_argument(root)`
        //      uses -- scan for the first OTP-layout `<root>/lib/<app>/ebin` entry
        //      and walk up to `<root>`).
        //   3. Fall back to the current working directory as a last resort (allows
        //      `cargo run` + dev-layout workloads to get a non-crashing answer;
        //      documented gap in scope doc).
        //
        // Design note: DREAM does not have a single installed root at v0.6.
        // The honest implementation is the env-var + code-path derivation above.
        // A future `$DREAM_ROOT` installer convention will make the answer stable
        // across runs; until then, derivation from the code path is the best proxy
        // for the directories a caller reaches via `code:root_dir() ++ "/lib"`.
        // See `docs/crates/dreamvm-code-server.md` for the design decision record.
        //
        // OTP source: `lib/kernel/src/code_server.erl:1029`.
        ("root_dir", 0) => {
            let dir = resolve_dream_root(ctx.code_path.as_deref());
            Some(Ok(charlist_from_str(&dir)))
        }

        // code:lib_dir/0 -> Filename (charlist)
        //
        // OTP: `code_server.erl::do_dir(Root, lib_dir, _) -> filename:append(Root, "lib")`.
        // Simply root_dir ++ "/lib".
        //
        // OTP source: `lib/kernel/src/code_server.erl:1027`.
        ("lib_dir", 0) => {
            let root = resolve_dream_root(ctx.code_path.as_deref());
            let lib = format!("{root}/lib");
            Some(Ok(charlist_from_str(&lib)))
        }

        // code:purge(Module) -> boolean()
        //
        // OTP: hard purge -- kill processes running old code, then remove old
        // generation. Returns `true` if any processes were killed; `false` if
        // old was absent or no processes needed killing.
        //
        // OTP source: `lib/kernel/src/code.erl:purge/1` -> `code_server` ->
        // `erts_code_purger.erl:do_purge/2`.
        //
        // Two-version registry: the `CodeServer` already tracks current + old
        // generations. `PurgerState::purge` drives `hard_purge` via the same
        // process table we have in `ctx.table`.
        ("purge", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let purger = dreamvm_code_server::PurgerState::new();
            let killed = {
                let server = ctx.code_server.as_deref_mut().unwrap();
                let outcome = purger.purge(&m, server, ctx.table);
                outcome.did_kill
            };
            Some(Ok(if killed { atom("true") } else { atom("false") }))
        }

        // code:soft_purge(Module) -> boolean()
        //
        // OTP: soft purge -- remove old generation ONLY if no process is running
        // it. Returns `true` if old was purged (or absent); `false` if consumers
        // exist.
        //
        // OTP source: `lib/kernel/src/code.erl:soft_purge/1` -> `code_server` ->
        // `erts_code_purger.erl:do_soft_purge/2`.
        ("soft_purge", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let purger = dreamvm_code_server::PurgerState::new();
            let ok = {
                let server = ctx.code_server.as_deref_mut().unwrap();
                purger.soft_purge(&m, server, ctx.table)
            };
            Some(Ok(if ok { atom("true") } else { atom("false") }))
        }

        // code:delete(Module) -> boolean()
        //
        // OTP: makes the current code for `Module` old, but does NOT kill any
        // processes. Returns `true` if successful, `false` if there is already
        // an old generation that must be purged first, or the module is not
        // loaded.
        //
        // OTP source: `lib/kernel/src/code.erl:delete/1` -> `code_server` ->
        // `code_server.erl::handle_call({delete, Mod})`.
        //
        // The `CodeServer` two-version model: `curr` -> `old` promotion is
        // exactly what happens during a hot reload when a new version is loaded.
        // `delete/1` promotes `curr` to `old` without installing a new `curr`
        // (so `curr` becomes `None` after the call). OTP's semantics:
        //   - module not loaded  -> `false`
        //   - old slot occupied  -> `false` (must purge first)
        //   - curr exists, old free -> promote curr->old, curr=None; `true`
        //
        // The registry does not have a standalone `delete` operation; we
        // implement it by directly manipulating the entry via `entry_mut`.
        ("delete", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let server = ctx.code_server.as_deref_mut().unwrap();
            let result = match server.entry_mut(&m) {
                None => false, // module not loaded
                Some(entry) => match (&entry.curr, &entry.old) {
                    (None, _) => false,          // not currently loaded (only old present)
                    (Some(_), Some(_)) => false, // old slot occupied, must purge first
                    (Some(_), None) => {
                        // Promote curr -> old; curr becomes None.
                        entry.old = entry.curr.take();
                        entry.repr_old = entry.repr.take();
                        true
                    }
                },
            };
            Some(Ok(if result { atom("true") } else { atom("false") }))
        }

        // code:load_binary(Module, Filename, Binary) ->
        //   {module, Module} | {error, What}
        //
        // OTP: loads a module from an in-memory binary (the `.beam` bytes).
        // `Filename` is advisory (used for error reporting and recording the
        // loaded-from path; DREAM records it in the `ModuleRepr` name field
        // since we don't track a per-module path string separately yet).
        //
        // OTP source: `lib/kernel/src/code.erl:load_binary/3` ->
        // `erlang:prepare_loading/2` -> `code_server` `load_module`.
        //
        // Constraints (per OTP):
        //   - `Module` must be an atom matching the module name in the binary.
        //   - `Filename` must be an atom or a charlist.
        //   - `Binary` must be a binary (the raw `.beam` bytes).
        //   - If the old generation slot is occupied, returns `{error, not_purged}`.
        //     Call `code:purge/1` first.
        //
        // Two-version registry: after successful load, old generation tracking
        // applies (if `curr` existed, it is promoted to `old`).
        ("load_binary", 3) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Ok(tuple(vec![atom("error"), atom("badarg")])));
            };
            // Filename arg: atom or charlist -- advisory; we accept both.
            if term_to_path_string(&args[1]).is_none() {
                return Some(Ok(tuple(vec![atom("error"), atom("badarg")])));
            }
            // Binary arg: must be a Repr::Binary carrying the .beam bytes.
            let beam_bytes = match &args[2].0 {
                Repr::Binary(b) => b.clone(),
                _ => return Some(Ok(tuple(vec![atom("error"), atom("badarg")]))),
            };
            // Parse the .beam bytes.
            let repr = match dreamvm_loader::parse_beam(&beam_bytes) {
                Ok(r) => r,
                Err(_) => return Some(Ok(tuple(vec![atom("error"), atom("badfile")]))),
            };
            // Verify the module name in the binary matches the given `Module`.
            if repr.name.as_str() != m.as_str() {
                return Some(Ok(tuple(vec![atom("error"), atom("badarg")])));
            }
            // Lower to IR.
            let atom_table = ctx.atom_table;
            let lower = |r: &dreamvm_loader::ModuleRepr| {
                dreamvm_ir::lower(r, &AtomTableLowerer(atom_table), bif_resolver)
            };
            let dream_module = match lower(&repr) {
                Ok(dm) => dm,
                Err(_) => return Some(Ok(tuple(vec![atom("error"), atom("badfile")]))),
            };
            // Register in the two-version model. Returns NotPurged when old slot
            // is occupied (OTP: `{error, not_purged}`).
            let server = ctx.code_server.as_deref_mut().unwrap();
            if server.load_module(std::sync::Arc::new(dream_module), std::sync::Arc::new(repr))
                == dreamvm_code_server::LoadResult::NotPurged
            {
                return Some(Ok(tuple(vec![atom("error"), atom("not_purged")])));
            }
            // Mirror into module_table snapshot so same-slot dispatch works.
            if let Some(dm) = server.lookup_current(&m) {
                splice_and_track_loaded(ctx, dm);
            }
            Some(Ok(tuple(vec![atom("module"), args[0].clone()])))
        }

        // code:atomic_load(Modules) -> ok | {error, [{Module, What}]}
        //
        // OTP: atomically loads a list of modules from binary or filename
        // entries. All-or-nothing: if any fails, none are committed.
        //
        // OTP source: `lib/kernel/src/code.erl:atomic_load/1` ->
        // `do_prepare_loading/1` -> `erlang:finish_loading/1`.
        //
        // Each list element is one of:
        //   Module          -- atom, load from code path (same as ensure_loaded)
        //   {Module, File, Binary} -- atom + filename + binary (same as load_binary)
        //
        // DREAM simplification: atomicity is advisory at v0.6 (single-scheduler;
        // no concurrent loaders). We validate + lower all entries first; if ALL
        // succeed, commit them. If any fail, return `{error, [{Mod, Reason}]}`
        // and commit nothing.
        //
        // Note: modules with on_load hooks raise `on_load_not_allowed` per OTP
        // but DREAM does not check for this at v0.6 (the on_load dispatch path
        // is deferred). Gap noted in scope doc.
        ("atomic_load", 1) => {
            if ctx.code_server.is_none() {
                return Some(Ok(atom("ok")));
            }

            // Collect and lower all entries.
            let mut prepared: Vec<(dreamvm_ir::DreamModule, dreamvm_loader::ModuleRepr)> =
                Vec::new();
            let mut errors: Vec<Term> = Vec::new();
            let mut cur = args[0].clone();

            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        let (mod_atom, beam_bytes_opt) = match &head.0 {
                            // Atom: load from code path.
                            Repr::Atom(a) => (a.atom().clone(), None),
                            // {Module, Filename, Binary}: explicit binary.
                            Repr::Tuple(elems) if elems.len() == 3 => {
                                let Repr::Atom(mod_idx) = &elems[0].0 else {
                                    errors.push(Term(Repr::Tuple(vec![
                                        head.clone(),
                                        atom("badarg"),
                                    ])));
                                    cur = tail;
                                    continue;
                                };
                                let Repr::Binary(b) = &elems[2].0 else {
                                    let mod_t = Term::atom(mod_idx.atom().clone());
                                    errors.push(Term(Repr::Tuple(vec![mod_t, atom("badarg")])));
                                    cur = tail;
                                    continue;
                                };
                                (mod_idx.atom().clone(), Some(b.clone()))
                            }
                            _ => {
                                errors.push(Term(Repr::Tuple(vec![head.clone(), atom("badarg")])));
                                cur = tail;
                                continue;
                            }
                        };

                        // Get .beam bytes: from binary arg or from code path.
                        let bytes = if let Some(b) = beam_bytes_opt {
                            b
                        } else {
                            let path = ctx.code_path.as_deref().unwrap();
                            match path.which(&mod_atom) {
                                None => {
                                    let mod_t = Term::atom(mod_atom.clone());
                                    errors.push(Term(Repr::Tuple(vec![mod_t, atom("nofile")])));
                                    cur = tail;
                                    continue;
                                }
                                Some(p) => match std::fs::read(&p) {
                                    Ok(b) => b,
                                    Err(_) => {
                                        let mod_t = Term::atom(mod_atom.clone());
                                        errors
                                            .push(Term(Repr::Tuple(vec![mod_t, atom("badfile")])));
                                        cur = tail;
                                        continue;
                                    }
                                },
                            }
                        };

                        let repr = match dreamvm_loader::parse_beam(&bytes) {
                            Ok(r) => r,
                            Err(_) => {
                                let mod_t = Term::atom(mod_atom.clone());
                                errors.push(Term(Repr::Tuple(vec![mod_t, atom("badfile")])));
                                cur = tail;
                                continue;
                            }
                        };
                        let atom_table = ctx.atom_table;
                        match dreamvm_ir::lower(&repr, &AtomTableLowerer(atom_table), bif_resolver)
                        {
                            Ok(dm) => prepared.push((dm, repr)),
                            Err(e) => {
                                let mod_t = Term::atom(mod_atom.clone());
                                let reason = atom(&e.to_string());
                                errors.push(Term(Repr::Tuple(vec![mod_t, reason])));
                            }
                        }
                        cur = tail;
                    }
                    _ => {
                        errors.push(Term(Repr::Tuple(vec![atom("badarg"), atom("badarg")])));
                        break;
                    }
                }
            }

            if !errors.is_empty() {
                let mut err_list = Term(Repr::Nil);
                for e in errors.into_iter().rev() {
                    err_list = Term(Repr::Cons(Box::new((e, err_list))));
                }
                return Some(Ok(tuple(vec![atom("error"), err_list])));
            }

            // All succeeded -- commit to CodeServer.
            let server = ctx.code_server.as_deref_mut().unwrap();
            for (dm, repr) in prepared {
                server.load_module(std::sync::Arc::new(dm), std::sync::Arc::new(repr));
            }
            Some(Ok(atom("ok")))
        }

        // -----------------------------------------------------------------------
        // OTP 27+ native coverage BIFs (code:coverage_support/{0,1}, etc.)
        //
        // These are real C BIFs in OTP 27+'s ERTS
        // (erts/emulator/beam/erl_bif_coverage.c), gated on the `BEAMASM` flag.
        // DREAM has no native coverage substrate, so:
        //
        //   - `code:coverage_support/0` returns `false` -- the critical gate that
        //     routes `cover.erl:has_native_coverage/0` to the existing form-patch
        //     path instead of the native substrate path.
        //     OTP source: `erl_bif_coverage.c:40-47` (BEAMASM gate, no-BEAMASM
        //     branch returns `am_false`).
        //
        //   - `code:get_coverage_mode/0` -> `none` (no mode set; DREAM never
        //     instruments at load time).
        //     OTP source: `erl_bif_coverage.c:100-120` (BEAMASM-only; badarg
        //     on non-BEAMASM runtimes -- we return `none` instead to keep
        //     callers that check the mode non-crashing).
        //
        //   - `code:get_coverage_mode/1` -> `none` (per-module mode, same
        //     rationale).
        //     OTP source: `erl_bif_coverage.c:123-159`.
        //
        //   - `code:get_coverage/2` -> `[]` (empty result list; no counters).
        //     OTP source: `erl_bif_coverage.c`; spec
        //     `lib/kernel/src/code.erl:2220-2232`.
        //
        //   - `code:reset_coverage/1` -> `ok` (no-op; nothing to reset).
        //     OTP source: `erl_bif_coverage.c:444`; spec
        //     `lib/kernel/src/code.erl:2347-2350`.
        //
        //   - `code:set_coverage_mode/1` -> `none` (previous mode; no-op).
        //     OTP source: `erl_bif_coverage.c:50-97`; spec
        //     `lib/kernel/src/code.erl:2318-2322`.
        //
        // Classification: all six arms are stubs. The critical correctness
        // invariant is `coverage_support/0 -> false`; the other five arms are
        // safe no-ops that keep callers from crashing when they probe the mode
        // or attempt to reset/set coverage.
        // -----------------------------------------------------------------------

        // code:coverage_support/0 -> false
        // CRITICAL: must return `false` so cover.erl:has_native_coverage/0
        // routes to its existing form-patch path rather than assuming a native
        // substrate that DREAM does not have.
        // OTP source: erts/emulator/beam/erl_bif_coverage.c:40-47.
        ("coverage_support", 0) => Some(Ok(atom("false"))),

        // code:get_coverage_mode/0 -> none
        // OTP source: erts/emulator/beam/erl_bif_coverage.c:100-120.
        ("get_coverage_mode", 0) => Some(Ok(atom("none"))),

        // code:get_coverage_mode/1 -> none
        // OTP source: erts/emulator/beam/erl_bif_coverage.c:123-159.
        ("get_coverage_mode", 1) => Some(Ok(atom("none"))),

        // code:get_coverage/2 -> []
        // OTP source: erts/emulator/beam/erl_bif_coverage.c; spec
        // lib/kernel/src/code.erl:2220-2232.
        ("get_coverage", 2) => Some(Ok(Term(Repr::Nil))),

        // code:reset_coverage/1 -> ok
        // OTP source: erts/emulator/beam/erl_bif_coverage.c:444; spec
        // lib/kernel/src/code.erl:2347-2350.
        ("reset_coverage", 1) => Some(Ok(atom("ok"))),

        // code:set_coverage_mode/1 -> none (previous mode; no-op)
        // OTP source: erts/emulator/beam/erl_bif_coverage.c:50-97; spec
        // lib/kernel/src/code.erl:2318-2322.
        ("set_coverage_mode", 1) => Some(Ok(atom("none"))),

        // code:all_loaded/0 -> [{Module, Loaded}]
        //
        // Returns a list of `{Module, Loaded}` tuples for every currently-loaded
        // module (i.e. every module with a live `curr` generation in the two-version
        // registry). `Loaded` is the absolute filesystem path as a charlist if one
        // was recorded (via `ensure_loaded` / `load_abs`), or the atom `preloaded`
        // for in-memory-only modules (`load_binary`, preLoaded boot modules).
        //
        // OTP source: `lib/kernel/src/code.erl:797` (`all_loaded/0 -> call(all_loaded)`)
        // + `lib/kernel/src/code_server.erl:354-356` (`handle_call(all_loaded)`)
        // + `lib/kernel/src/code_server.erl:1427-1429` (`all_loaded/1`: ETS select
        // on `{M, _}` where `is_atom(M)`, which is every loaded module record).
        ("all_loaded", 0) => {
            let server = ctx.code_server.as_deref().unwrap();
            // Collect {Module, Loaded} pairs for every module with a current
            // generation. Ordering is unspecified in OTP (ETS select order); we
            // produce a deterministic reverse-insertion order here by collecting
            // then reversing, matching OTP's "whatever the ETS hash order is"
            // contract of unspecified-but-stable-within-a-session.
            let mut pairs: Vec<Term> = server
                .iter()
                .filter(|(_, entry)| entry.curr.is_some())
                .map(|(name, entry)| {
                    let mod_term = Term::atom(name.clone());
                    let loaded = match &entry.source_path {
                        Some(p) => charlist_from_str(&p.to_string_lossy()),
                        None => atom("preloaded"),
                    };
                    Term(Repr::Tuple(vec![mod_term, loaded]))
                })
                .collect();
            // Build a proper list from the collected pairs.
            let mut acc = Term(Repr::Nil);
            for pair in pairs.drain(..).rev() {
                acc = Term(Repr::Cons(Box::new((pair, acc))));
            }
            Some(Ok(acc))
        }

        // code:module_status/0 -> [{Module, Status}]
        //
        // Returns `[{Module, Status}]` for every currently-loaded module, where
        // Status is the same as `module_status/1`.
        //
        // OTP source: `lib/kernel/src/code.erl:2055-2056`:
        //   `module_status() -> module_status([M || {M, _} <- all_loaded()])`.
        // So /0 delegates to /1 over the full loaded-module set.
        //
        // OTP: `module_status/0` added in OTP 23.0
        // (see `lib/kernel/src/code.erl` changelog).
        ("module_status", 0) => {
            let server = ctx.code_server.as_deref().unwrap();
            let path = ctx.code_path.as_deref().unwrap();
            // Collect every loaded module name then compute status for each.
            let modules: Vec<erly_symbols::Atom> = server
                .iter()
                .filter(|(_, entry)| entry.curr.is_some())
                .map(|(name, _)| name.clone())
                .collect();
            let pairs: Vec<Term> = modules
                .iter()
                .map(|name| {
                    let status = code_module_status(name, server, path);
                    let mod_term = Term::atom(name.clone());
                    let status_term =
                        Term::atom(erly_symbols::Atom::from_utf8(status.as_bytes()).expect("atom"));
                    Term(Repr::Tuple(vec![mod_term, status_term]))
                })
                .collect();
            let mut acc = Term(Repr::Nil);
            for pair in pairs.into_iter().rev() {
                acc = Term(Repr::Cons(Box::new((pair, acc))));
            }
            Some(Ok(acc))
        }

        // code:objfile_extension/0 -> ".beam"  (charlist)
        //
        // OTP: `lib/kernel/src/code.erl:541-542` delegates to
        // `init:objfile_extension/0`; `erts/preloaded/src/init.erl:1843-1845`
        // is a pure function that returns `".beam"` directly.
        //
        // DREAM has no init process; `code.erl` auto-loading would fall
        // through to `init.erl`'s function which can block at the
        // `request(objfile_extension)` path in older code. We intercept
        // here and return the only valid value for a BEAM-compatible runtime.
        //
        // OTP source: `erts/preloaded/src/init.erl:1843-1845`.
        //
        // Used by `test_server:init_target_info/0` at `test_server.erl:68`:
        //   `[$.|Emu] = code:objfile_extension()`
        // where `Emu` ends up as the emulator string in target info.
        ("objfile_extension", 0) => Some(Ok(charlist_from_str(".beam"))),

        // code:module_status/1 -> Status
        //
        // Returns the status of a single module relative to its object file on disk:
        //
        //   - `not_loaded`  -- module is not in the registry (no `curr` generation).
        //   - `loaded`      -- module is loaded and the on-disk file has the same MD5,
        //                      OR the module is preloaded / has no recorded path.
        //   - `removed`     -- module is loaded but no `.beam` file can be found on
        //                      the current code path.
        //   - `modified`    -- module is loaded and a `.beam` file exists on the path,
        //                      but its MD5 differs from the loaded generation's MD5.
        //
        // Argument: `Module` -- atom naming the module.
        // Raises `badarg` if the argument is not an atom.
        //
        // OTP source: `lib/kernel/src/code.erl:2088-2119` (`module_status/1`).
        // Key OTP rules (lines 2093-2119):
        //   `is_loaded(M) == false`       -> `not_loaded`
        //   `{file, preloaded}`           -> `loaded`
        //   `{file, cover_compiled}`      -> `removed` | `modified` (cover branch)
        //   `{file, []}`                  -> `loaded`   (empty path = generated code)
        //   `{file, Path}` where Path != [] ->
        //       which(M, PathFiles) == non_existing -> `removed`
        //       else MD5 match                       -> `loaded` | `modified`
        //
        // DREAM differences:
        //   - Cover-compiled modules are not a DREAM concept at v0.6; the
        //     `cover_compiled` atom never appears as a source_path value (the
        //     branch is unreachable in DREAM). The OTP cover branch is omitted.
        //   - Path MD5 comparison uses `code_path.read_module_bytes` (handles .ez
        //     archives transparently) rather than direct `std::fs::read`.
        ("module_status", 1) => {
            let Some(m) = module_atom(&args[0]) else {
                return Some(Err(Exception::badarg_no_interner()));
            };
            let server = ctx.code_server.as_deref().unwrap();
            let path = ctx.code_path.as_deref().unwrap();
            let status = code_module_status(&m, server, path);
            Some(Ok(Term::atom(
                erly_symbols::Atom::from_utf8(status.as_bytes()).expect("atom"),
            )))
        }

        _ => None,
    }
}

/// Resolve the DREAM installation root directory for `code:root_dir/0`.
///
/// Resolution order:
///   1. `$DREAM_ROOT` environment variable -- set by the installer or deployment
///      tooling, gives the exact root without heuristics.
///   2. Code-path derivation -- scan the code path for the first entry in an
///      OTP-layout `<root>/lib/<app>/ebin/` directory and return `<root>`.
///      This is the same heuristic `derive_otp_root_from_code_path` uses for
///      `init:get_argument(root)`.
///   3. Current working directory -- last resort; avoids a crash when neither
///      `$DREAM_ROOT` is set nor the code path has an OTP-layout entry. This
///      happens with `cargo run` and ad-hoc test invocations.
///
/// Design note: DREAM does not have a fixed install root at v0.6. Until an
/// `$DREAM_ROOT` installer convention is established, callers that compute
/// paths via `code:root_dir() ++ "/lib"` will get a best-effort answer from
/// the code-path heuristic. See `docs/crates/dreamvm-code-server.md`.
fn resolve_dream_root(code_path: Option<&dreamvm_code_server::CodePath>) -> String {
    // Priority 1: explicit env var.
    if let Ok(root) = std::env::var("DREAM_ROOT")
        && !root.is_empty()
    {
        return root;
    }
    // Priority 2: derive from the code path.
    if let Some(path) = code_path
        && let Some(root) = derive_otp_root_from_code_path(path)
    {
        return root;
    }
    // Priority 3: current working directory.
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_owned())
}

/// Compute the OTP `module_status()` for a single module.
///
/// Returns a `&'static str` naming the status atom:
///
/// - `"not_loaded"` -- no `curr` generation in the registry.
/// - `"loaded"` -- module is loaded and the on-disk file (if any) has the
///   same MD5 checksum as the loaded generation.
/// - `"removed"` -- module is loaded but no `.beam` file can be found on the
///   current code path.
/// - `"modified"` -- module is loaded, a `.beam` file exists on the path, but
///   its MD5 differs from the loaded generation's MD5.
///
/// OTP source: `lib/kernel/src/code.erl:2093-2119` (`module_status/2`, the
/// inner 2-arg helper called by both `module_status/0` and `module_status/1`).
///
/// Status rules (OTP-faithful):
///
/// 1. `is_loaded(M) == false`   -> `not_loaded`
/// 2. `{file, preloaded}` (no recorded source path) -> `loaded`
/// 3. `{file, []}` (empty string path = generated code) -> `loaded`
///    OTP: `{file, []} -> loaded` (line 2104).
/// 4. Path exists: `which(M)` on current path:
///    - not found -> `removed`
///    - found: MD5 of disk file vs loaded repr:
///      - same -> `loaded`
///      - different -> `modified`
///
/// DREAM omits the `cover_compiled` branch: that is an OTP-specific
/// instrumentation path (Cover compilation writes directly to memory, no .beam
/// file created). DREAM has no Cover substrate at v0.6; source_path never
/// contains the atom `cover_compiled`.
fn code_module_status(
    name: &erly_symbols::Atom,
    server: &dreamvm_code_server::CodeServer,
    path: &dreamvm_code_server::CodePath,
) -> &'static str {
    // Rule 1: not loaded at all.
    if !server.is_loaded(name) {
        return "not_loaded";
    }
    // Rule 2: no recorded source path -> preloaded or load_binary with no path.
    let source_path = server.source_path(name);
    let Some(recorded_path) = source_path else {
        return "loaded";
    };
    // Rule 3: empty recorded path -> generated code (same as OTP `{file, []}`).
    if recorded_path.as_os_str().is_empty() {
        return "loaded";
    }
    // Rule 4: look up the current .beam file on the code path.
    match path.read_module_bytes(name) {
        None => "removed",
        Some(bytes) => {
            // Compare the on-disk MD5 against the loaded generation's MD5.
            // The loaded repr carries the MD5 computed at load time; we parse
            // the disk bytes to get the current on-disk MD5.
            let disk_md5 = dreamvm_loader::parse_beam(&bytes)
                .map(|r| r.md5)
                .unwrap_or([0u8; 16]);
            let loaded_md5 = server
                .entry(name)
                .and_then(|e| e.repr.as_ref())
                .map(|r| r.md5)
                .unwrap_or([0u8; 16]);
            if loaded_md5 == disk_md5 {
                "loaded"
            } else {
                "modified"
            }
        }
    }
}

/// Resolve `code:lib_dir(App[, Sub])` / `code:priv_dir(App)` against the code
/// path: find the app's `<App>/ebin` (or `<App>-<vsn>/ebin`) dir on the path,
/// take its parent as the lib dir, optionally append `Sub`. Returns a charlist
/// path or `{error, bad_name}` (OTP's outcome when the app is not on the path).
fn lib_dir_outcome(ctx: &ProcessBifCtx<'_>, app_term: &Term, sub: Option<&str>) -> Term {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let Some(app) = (match &app_term.0 {
        Repr::Atom(a) => Some(a.atom().as_str().to_owned()),
        _ => None,
    }) else {
        return Term(Repr::Tuple(vec![atom("error"), atom("bad_name")]));
    };
    let path = match ctx.code_path.as_deref() {
        Some(p) => p,
        None => return Term(Repr::Tuple(vec![atom("error"), atom("bad_name")])),
    };
    // The app's lib dir is the parent of an `ebin` dir whose grandparent dir
    // name is `<App>` or `<App>-<vsn>`.
    for ebin in path.get_path() {
        if ebin.file_name().and_then(|n| n.to_str()) != Some("ebin") {
            continue;
        }
        let Some(lib) = ebin.parent() else { continue };
        let matches = lib
            .file_name()
            .and_then(|n| n.to_str())
            .map(|name| name == app || name.starts_with(&format!("{app}-")))
            .unwrap_or(false);
        if matches {
            let mut dir = lib.to_path_buf();
            if let Some(s) = sub {
                dir.push(s);
            }
            return charlist_from_str(&dir.to_string_lossy());
        }
    }
    Term(Repr::Tuple(vec![atom("error"), atom("bad_name")]))
}

/// Intercept an `erlang:Func/Arity` external call that needs scheduler-owned
/// state (code-server registry, atom table, runtime constants) and that the
/// pure `#[bif]` macro surface cannot reach. Returns `Some(Ok(term))` /
/// `Some(Err(exc))` when the MFA is handled; `None` when unrecognised so the
/// dispatch loop falls through to the pure `BifTable` (which is where the
/// many bread-and-butter `erlang:*` BIFs live).
///
/// This is the v0.5 Phase 2 (batch 2) analogue of [`dispatch_code_bif`] /
/// [`dispatch_application_controller`] for `erlang:*` and `erts_internal:*`
/// boot primitives the survey at `docs/process/phase2-bif-survey.md` named
/// as P0/P1. New scheduler-state-aware BIFs land here so the per-arm dispatch
/// in the call sites stays a single match.
///
/// `bif_resolver` is needed by the code-loading arms (`finish_loading/1`) to
/// lower a freshly-parsed `ModuleRepr` to a `DreamModule` -- the same lowering
/// `dispatch_code_bif` performs for `code:ensure_loaded`. The resolver is
/// always the scheduler's `BifTable`, threaded in from the call sites.
fn dispatch_runtime_bif(
    module_name: &str,
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    bif_resolver: &impl dreamvm_ir::BifResolver,
    caller_pid: &erly_symbols::Pid,
) -> Option<Result<Term, Exception>> {
    // Route erts_internal:* to its own handler; fall through for erlang:*.
    if module_name == "erts_internal" {
        return dispatch::runtime_erts_internal::dispatch_erts_internal_bif(
            func_name, arity, args, ctx, caller_pid,
        );
    }
    // erlang:alias/{0,1} and erlang:unalias/1 -- process-context BIFs that create
    // and deactivate message aliases. These are in PROCESS_BIF_REGISTRY but need
    // intercepting here to ensure they reach the correct dispatch path even when
    // erlang.beam is loaded in the module table (otherwise the nif_error(undefined)
    // stub body in erlang.beam would execute, raising error:undefined).
    //
    // OTP source: erts/preloaded/src/erlang.erl alias/0,1 + unalias/1;
    //             erts/emulator/beam/bif.c alias_0, alias_1, unalias_1.
    //
    // The intercept is placed here (in dispatch_runtime_bif) rather than in
    // dispatch_erlang_runtime_bif because we need the `caller_pid` argument,
    // which is only available at this level.
    if module_name == "erlang" {
        match (func_name, arity) {
            ("alias", 0) | ("alias", 1) | ("unalias", 1) => {
                if let Some(idx) = ctx.process_bif_table.lookup(module_name, func_name, arity) {
                    let caller = Pid::new(caller_pid.clone());
                    return Some(
                        ctx.process_bif_table
                            .dispatch(idx, &caller, args, ctx.table)
                            .map(|r| match r {
                                dreamvm_error::BifReturn::Term(t) => t,
                                _ => unreachable!(
                                    "alias/unalias BIFs do not trap or use HO dispatch"
                                ),
                            }),
                    );
                }
            }
            _ => {}
        }
    }
    dispatch_erlang_runtime_bif(func_name, arity, args, ctx, bif_resolver)
}

/// Inner handler for `erlang:*` runtime BIFs requiring scheduler state.
///
/// Handles only `module_name == "erlang"` entries; called from
/// [`dispatch_runtime_bif`] after routing `erts_internal:*` to
/// [`dispatch_erts_internal_bif`].
fn dispatch_erlang_runtime_bif(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    bif_resolver: &impl dreamvm_ir::BifResolver,
) -> Option<Result<Term, Exception>> {
    // Fan-out: try each sub-dispatcher in turn.
    // code-loading arms (module_loaded, check_process_code, get_module_info,
    // finish_loading, finish_after_on_load, load_nif, check_old_code)
    if let Some(r) = dispatch::runtime_code_loading::dispatch_code_loading_bif(
        func_name,
        arity,
        args,
        ctx,
        bif_resolver,
    ) {
        return Some(r);
    }

    // Remaining arms: system_info, memory, statistics.
    match (func_name, arity) {
        ("system_info", 1) => {
            // Atom-form key: e.g. erlang:system_info(otp_release).
            // Tuple-form key: e.g. erlang:system_info({wordsize, internal}).
            // OTP source: erl_bif_info.c::system_info_1 -- handles both
            // atom keys and specific tuple keys like {wordsize, internal|external}.
            let key = match &args[0].0 {
                Repr::Atom(a) => a.atom().as_str().to_string(),
                Repr::Tuple(elems) if !elems.is_empty() => {
                    // Synthesise a string key from the tuple shape so
                    // `system_info_value` can handle it with a single match arm.
                    // Supported shapes:
                    //   {wordsize, internal} -> "wordsize_internal"
                    //   {wordsize, external} -> "wordsize_external"
                    // Unknown tuple shapes fall through to badarg (OTP-compat).
                    match (&elems[0].0, elems.get(1).map(|t| &t.0)) {
                        (Repr::Atom(head), Some(Repr::Atom(tail))) => {
                            format!("{}_{}", head.atom().as_str(), tail.atom().as_str())
                        }
                        _ => return Some(Err(Exception::badarg_no_interner())),
                    }
                }
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            match dispatch::runtime_system_info::system_info_value(&key, ctx) {
                Some(v) => Some(Ok(v)),
                None => Some(Err(Exception::badarg_no_interner())),
            }
        }
        ("memory", 0) => dispatch::runtime_memory::dispatch_memory_0(ctx),
        ("memory", 1) => dispatch::runtime_memory::dispatch_memory_1(args, ctx),
        ("statistics", 1) => {
            let key = match &args[0].0 {
                Repr::Atom(a) => a.atom().as_str().to_string(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            match dispatch::runtime_statistics::statistics_value(&key, ctx) {
                Some(v) => Some(Ok(v)),
                None => Some(Err(Exception::badarg_no_interner())),
            }
        }
        _ => None,
    }
}

// module_info_answer, extract_prepared_code_bytes, and the code-loading BIF
// arms live in dispatch::runtime_code_loading.

/// A `dreamvm_ir::AtomLowerer` over a borrowed `AtomTable`, used by the `code:*`
/// load BIFs to lower a freshly-resolved `.beam` to IR (the same lowering the
/// scheduler's auto-load hook performs).
pub(crate) struct AtomTableLowerer<'a>(&'a dreamvm_atom_table::AtomTable);

impl dreamvm_ir::AtomLowerer for AtomTableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in code:* IR lowering")
    }
}

/// Synchronously load `module` from `path` into `server`, returning the loaded
/// current-generation `DreamModule` (D1b inline-load).
///
/// This is the in-interpreter analogue of `Scheduler::ensure_module_loaded`: it
/// is used by the `apply_fun` re-entry path, which runs a closure body in a
/// non-preemptible recursive dispatch loop that CANNOT do a scheduler
/// round-trip to satisfy an `InterpError::ModuleNotLoaded` signal. Instead, on
/// a closure-body cross-module miss, `apply_fun_inner` loads the target module
/// inline here and re-dispatches in place (the closure-body interpreter state is
/// preserved on the process across the `dispatch_loop` return).
///
/// Returns:
/// - `Ok(Some(dm))` -- loaded (or already present); `dm` is the current
///   generation, ready to splice into the module tables.
/// - `Ok(None)` -- `<module>.beam` not found on the code path (OTP `nofile`);
///   the caller arms the `failed_autoload` hint so the re-dispatch raises undef.
/// - `Err(())` -- found but failed to read/parse/lower; same undef treatment
///   (a malformed `.beam` is user data -- degrade per resilience.md, not crash).
fn inline_load_module(
    server: &mut dreamvm_code_server::CodeServer,
    path: &dreamvm_code_server::CodePath,
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_resolver: &impl dreamvm_ir::BifResolver,
    module: &erly_symbols::Atom,
) -> Result<Option<Arc<DreamModule>>, ()> {
    dispatch_trace::trace_autoload_entry(module.as_str());
    let lower = |repr: &dreamvm_loader::ModuleRepr| {
        dreamvm_ir::lower(repr, &AtomTableLowerer(atom_table), bif_resolver)
    };
    match server.ensure_loaded(module, path, lower) {
        Ok(_) => {
            dispatch_trace::trace_autoload_exit(module.as_str(), "ok (inline)");
            Ok(server.lookup_current(module))
        }
        Err(dreamvm_code_server::CodeServerError::NoFile(_)) => {
            dispatch_trace::trace_autoload_exit(module.as_str(), "nofile (inline)");
            Ok(None)
        }
        Err(e) => {
            dispatch_trace::trace_autoload_exit(module.as_str(), "error (inline)");
            dispatch_trace::trace_autoload_error(module.as_str(), &e.to_string());
            Err(())
        }
    }
}

/// A `Term` rendered as a UTF-8 string when it is an atom, a binary, or a
/// string-shaped charlist. Used for `.app` `vsn`/`description` values, which
/// OTP carries as strings.
fn term_to_string(term: &Term) -> Option<String> {
    match &term.0 {
        Repr::Atom(a) => Some(a.atom().as_str().to_owned()),
        Repr::Binary(b) => String::from_utf8(b.clone()).ok(),
        Repr::Nil => Some(String::new()),
        Repr::Cons(_) => {
            // charlist -> String
            let mut s = String::new();
            for ch in proper_list_iter(term) {
                if let Repr::Int(c) = ch.0
                    && (0..=0x10FFFF).contains(&c)
                    && let Some(ch) = char::from_u32(c as u32)
                {
                    s.push(ch);
                } else {
                    return None;
                }
            }
            Some(s)
        }
        _ => None,
    }
}

/// Iterate the elements of a proper list term (stops at the first non-cons).
fn proper_list_iter(list: &Term) -> impl Iterator<Item = Term> + '_ {
    let mut cur = list.clone();
    std::iter::from_fn(move || {
        if let Repr::Cons(pair) = &cur.0 {
            let head = pair.0.clone();
            cur = pair.1.clone();
            Some(head)
        } else {
            None
        }
    })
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
            y_top: 0,
            call_stack: Vec::new(),
            catch_stack: Vec::new(),
            module_catch_stack: Vec::new(),
            fcalls: P::SLOT_BUDGET,
            ip: 0,
            pid,
            exception: None,
            module: None,
            bif_table: None,
            module_table: None,
            dispatch_module: None,
            pdict: Vec::new(),
            apply_fun_depth: 0,
            fr_regs: Vec::new(),
            failed_autoload: None,
            pending_apply_fun: Vec::new(),
            caught_stacktrace: Term(Repr::Nil),
            trace_flags: 0,
            save_calls_depth: None,
            _policy: std::marker::PhantomData,
        }
    }

    /// D1b auto-load decision: if a prior scheduler load attempt for `module`
    /// already failed (the hint is set and names this module), consume the hint
    /// and return `true` -- the dispatch site must raise `undef` rather than
    /// signal [`InterpError::ModuleNotLoaded`] again. Otherwise return `false`
    /// (the site signals `ModuleNotLoaded` so the scheduler attempts the load).
    ///
    /// Consuming (clearing) the hint ensures a single failed module does not
    /// poison a later, unrelated cross-module call in the same process.
    pub fn autoload_already_failed(&mut self, module: &AtomIndex) -> bool {
        if self.failed_autoload.as_ref() == Some(module) {
            self.failed_autoload = None;
            true
        } else {
            // A hint for a *different* module is stale (the retry resolved a
            // different miss); clear it so it cannot mis-fire later.
            self.failed_autoload = None;
            false
        }
    }

    // -----------------------------------------------------------------------
    // Process-dictionary operations
    // -----------------------------------------------------------------------

    /// Look up `key` in the process dictionary.
    ///
    /// Returns the associated value if found, or the atom `undefined` if the
    /// key is absent.
    ///
    /// Key equality uses `==` (not `=:=`): numeric coercion applies, so
    /// `1` and `1.0` are the same key.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `get_1`.
    pub fn pdict_get(&self, key: &Term) -> Term {
        for (k, v) in &self.pdict {
            if k.cmp_equiv_eq(key) {
                return v.clone();
            }
        }
        // No match: return the atom 'undefined'.
        static UNDEFINED: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let a = UNDEFINED
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is a valid atom")
            })
            .clone();
        Term::atom(a)
    }

    /// Store `(key, value)` in the process dictionary.
    ///
    /// Returns the old value for `key`, or the atom `undefined` if the key
    /// was not previously set.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `put_2`.
    pub fn pdict_put(&mut self, key: Term, value: Term) -> Term {
        for (k, v) in &mut self.pdict {
            if k.cmp_equiv_eq(&key) {
                let old = v.clone();
                *v = value;
                return old;
            }
        }
        // Key absent: insert and return 'undefined'.
        self.pdict.push((key, value));
        static UNDEFINED: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let a = UNDEFINED
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is a valid atom")
            })
            .clone();
        Term::atom(a)
    }

    /// Erase `key` from the process dictionary.
    ///
    /// Returns the old value, or `undefined` if absent.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `erase_1`.
    pub fn pdict_erase(&mut self, key: &Term) -> Term {
        if let Some(pos) = self.pdict.iter().position(|(k, _)| k.cmp_equiv_eq(key)) {
            let (_, v) = self.pdict.remove(pos);
            return v;
        }
        static UNDEFINED: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let a = UNDEFINED
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is a valid atom")
            })
            .clone();
        Term::atom(a)
    }

    /// Return the entire process dictionary as a proper list of `{Key, Value}`
    /// tuples.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `get_0`. The list element order is the
    /// internal storage order; OTP makes no ordering guarantee either.
    pub fn pdict_to_list(&self) -> Term {
        let mut list = Term(Repr::Nil);
        for (k, v) in self.pdict.iter().rev() {
            let pair = Term(Repr::Tuple(vec![k.clone(), v.clone()]));
            list = Term(Repr::Cons(Box::new((pair, list))));
        }
        list
    }

    /// Erase the entire process dictionary and return its previous contents
    /// as a proper list of `{Key, Value}` tuples.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `erase_0`.
    pub fn pdict_erase_all(&mut self) -> Term {
        let prior = self.pdict_to_list();
        self.pdict.clear();
        prior
    }

    /// Return the keys of the process dictionary as a proper list.
    ///
    /// OTP: `erts/emulator/beam/bif.c` `get_keys_0`.
    pub fn pdict_keys(&self) -> Term {
        let mut list = Term(Repr::Nil);
        for (k, _) in self.pdict.iter().rev() {
            list = Term(Repr::Cons(Box::new((k.clone(), list))));
        }
        list
    }

    /// Return the keys of the process dictionary whose value matches `value`
    /// (under `==`, the same coercive equality the rest of the pdict API
    /// uses).
    ///
    /// OTP: `erts/emulator/beam/bif.c` `get_keys_1`.
    pub fn pdict_keys_for_value(&self, value: &Term) -> Term {
        let mut list = Term(Repr::Nil);
        for (k, v) in self.pdict.iter().rev() {
            if v.cmp_equiv_eq(value) {
                list = Term(Repr::Cons(Box::new((k.clone(), list))));
            }
        }
        list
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
    /// Called by `#[bif]`-generated pool wrappers when the BIF returns
    /// `Err(exc)` or panics in the `catch_unwind` branch. The wrapper
    /// returns `Term::NON_VALUE` as a sentinel.
    ///
    /// Also called directly by the scheduler's `resume_completed_traps`
    /// when a blocking I/O BIF's future resolves with `Err(exc)`.
    ///
    /// **Consumer**: `Dispatcher::run()` drains `process.exception` at
    /// slot entry (before executing any instruction) and routes it through
    /// `raise_exception`, consulting catch/try frames exactly as a normal
    /// `InterpError::Exception` from `dispatch_instr`.
    ///
    /// Direct `BifTable::dispatch` calls (the current interpreter hot path)
    /// return `Err(Exception)` directly to the dispatch arm and do not touch
    /// this field. This field is only used by the pool/JIT wrapper path and
    /// the trap-resume scheduler path.
    pub fn set_exception(&mut self, exc: Exception) {
        assert!(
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
    type Ctx<'a> = ProcessBifCtx<'a>;

    fn set_exception(&mut self, exc: Exception) {
        self.set_exception(exc);
    }

    fn charge_reductions(&mut self, cost: u32) {
        self.charge_reductions(cost);
    }

    /// Invoke a fun term with the given args, returning its result or the
    /// exception it raised.
    ///
    /// Dispatches synchronously: constructs a fresh entry into the dispatch loop
    /// at the closure's entry label, with the captured environment bound into
    /// X-registers following the argument registers (matching OTP's `call_fun`
    /// semantics: env slots occupy X[arity..arity+num_free]).
    ///
    /// For v0.4, this path requires `self.module` to be set (it is set by
    /// `dispatch_loop` at entry). If called outside the dispatch loop context
    /// (i.e. `self.module` is `None`), raises `error:badarg`.
    ///
    /// When `ctx` is `Some`, the recursive `dispatch_loop` call receives the
    /// same `ProcessBifCtx` that the calling HO BIF held -- so funs invoked
    /// from `lists:foreach/2`, `ets:foldl/3`, `maps:fold/3`, etc., regain
    /// access to `spawn/send/monitor/ets:*/lists:*/maps:*` and other
    /// process-aware BIFs. When `None`, the fun body runs without a
    /// process-BIF context (matches pre-A4-fixup behaviour, used only by
    /// unit tests and HO BIF invocations outside a scheduler slot).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_call_fun` --
    /// the C BEAM dispatches via `apply_fun` in `beam_common.c:1650-1706`.
    fn apply_fun(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut ProcessBifCtx<'_>>,
    ) -> Result<Term, Exception> {
        // Recursion depth-guard (A.18 / #54 chunk 7 decision: keep).
        //
        // `apply_fun_inner` still re-enters the dispatch loop on the native
        // stack for the synchronous fallback path: external funs (`fun M:F/A`)
        // and any legacy HO BIF that calls `process.apply_fun(...)` directly.
        // Migrated HO BIFs (ets:foldl, maps:update_with) use `setup_closure_entry`
        // + `ApplyFunCall` and bypass this guard.
        //
        // A pathological chain of external-fun calls that re-enter apply_fun
        // (~10k deep) would overflow the OS stack and segfault the VM --
        // strictly worse than a typed error. Refuse to recurse past
        // APPLY_FUN_MAX_DEPTH with a catchable `error:system_limit` (OTP's
        // resource-exhaustion reason; `beam_common.c` sets `freason =
        // SYSTEM_LIMIT`). The depth is decremented unconditionally after the
        // inner call returns -- covering both the normal-return and the
        // exception-unwind (`Err`) paths -- so a caught system_limit never
        // leaves the counter stuck high. See [`APPLY_FUN_MAX_DEPTH`].
        if self.apply_fun_depth >= APPLY_FUN_MAX_DEPTH {
            return Err(system_limit_exception());
        }
        self.apply_fun_depth += 1;
        let result = self.apply_fun_inner(fun_term, args, ctx);
        self.apply_fun_depth = self.apply_fun_depth.saturating_sub(1);
        result
    }

    fn setup_closure_entry(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut ProcessBifCtx<'_>>,
    ) -> Result<Option<()>, Exception> {
        // Delegate to the inherent method on ProcessImpl.
        ProcessImpl::setup_closure_entry(self, fun_term, args, ctx)
    }
}

// ---------------------------------------------------------------------------
// ProcessImpl::setup_closure_entry -- inherent method for BifProcess trait impl
// ---------------------------------------------------------------------------

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Set up a regular (label-bearing) closure for asynchronous trap+resume
    /// dispatch (#54 chunks 4-5). Returns `Ok(Some(()))` on success; the
    /// caller then returns `BifReturn::ApplyFunCall { cont }` and the
    /// dispatcher issues `InterpError::ApplyFunRequested`.
    ///
    /// Only handles regular closures (fun_label != `u32::MAX`). Returns
    /// `Ok(None)` for external funs (native BIF or external user-module
    /// reference) so the BIF body can fall back to `apply_fun`.
    ///
    /// After `Ok(Some(()))` returns:
    /// - `self.ip` is at the closure's entry label offset.
    /// - `self.call_stack` has `APPLY_FUN_RETURN_SENTINEL` on top.
    /// - `self.x_regs[0..arity]` hold `args`; `self.x_regs[arity..]` hold
    ///   the closure's captured environment (env slots).
    fn setup_closure_entry(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut ProcessBifCtx<'_>>,
    ) -> Result<Option<()>, Exception> {
        let closure = match &fun_term.0 {
            Repr::Fun(f) => f.as_ref().clone(),
            _ => {
                return Err(dreamvm_error::Exception::badfun_no_interner(
                    fun_term.clone(),
                ));
            }
        };

        let expected_arity = closure.arity as usize;
        if args.len() != expected_arity {
            let args_list = args.iter().rev().fold(Term(Repr::Nil), |acc, t| {
                Term(Repr::Cons(Box::new((t.clone(), acc))))
            });
            return Err(dreamvm_error::Exception::badarity_no_interner(
                fun_term.clone(),
                args_list,
            ));
        }

        // External fun: fall back to synchronous apply_fun.
        if closure.fun_label == u32::MAX {
            return Ok(None);
        }

        // Regular closure: resolve module.
        let bif_table_for_autoload = self.bif_table.as_ref().map(Arc::clone);
        let home_module = self.module.as_ref();
        let mut ctx = ctx;
        let module = if let Some(home) = home_module {
            if home.name == closure.module {
                Arc::clone(home)
            } else {
                let from_table = self
                    .module_table
                    .as_ref()
                    .and_then(|mt| mt.get(&closure.module))
                    .map(Arc::clone);
                match from_table {
                    Some(m) => m,
                    None => {
                        // Try autoload.
                        let loaded = match (ctx.as_deref_mut(), bif_table_for_autoload.as_ref()) {
                            (Some(c), Some(bt)) => {
                                match (c.code_server.as_deref_mut(), c.code_path.as_deref()) {
                                    (Some(server), Some(path)) => inline_load_module(
                                        server,
                                        path,
                                        c.atom_table,
                                        bt.as_ref(),
                                        closure.module.atom(),
                                    ),
                                    _ => Ok(None),
                                }
                            }
                            _ => Ok(None),
                        };
                        match loaded {
                            Ok(Some(dm)) => {
                                splice_autoloaded_module(
                                    &mut self.module_table,
                                    ctx,
                                    Arc::clone(&dm),
                                );
                                dm
                            }
                            Ok(None) | Err(()) => {
                                return Err(dreamvm_error::Exception::badfun_no_interner(
                                    fun_term.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        } else {
            return Err(dreamvm_error::Exception::badarg_no_interner());
        };

        // Resolve entry label.
        let entry_ip = module
            .label_offsets
            .get(&Label(closure.fun_label))
            .copied()
            .ok_or_else(|| dreamvm_error::Exception::badfun_no_interner(fun_term.clone()))?;

        // Set up X-registers: args then env.
        for (i, arg) in args.iter().enumerate() {
            self.x_regs[i] = arg.clone();
        }
        for (i, env_term) in closure.env.iter().enumerate() {
            self.x_regs[expected_arity + i] = env_term.clone();
        }

        // Push APPLY_FUN_RETURN_SENTINEL and set ip to closure entry.
        self.call_stack.push(ReturnFrame {
            return_ip: APPLY_FUN_RETURN_SENTINEL,
            return_module: Some(Arc::clone(&module)),
            caller_y_top: 0, // sentinel -- y_top restore not reached for this frame
        });
        self.ip = entry_ip;

        Ok(Some(()))
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// The real body of [`BifProcess::apply_fun`]. The public trait method
    /// wraps this with the [`APPLY_FUN_MAX_DEPTH`] recursion depth-guard;
    /// see that method for the rationale.
    fn apply_fun_inner(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut ProcessBifCtx<'_>>,
    ) -> Result<Term, Exception> {
        let closure = match &fun_term.0 {
            Repr::Fun(f) => f.as_ref().clone(),
            _ => {
                return Err(dreamvm_error::Exception::badfun_no_interner(
                    fun_term.clone(),
                ));
            }
        };

        let expected_arity = closure.arity as usize;
        if args.len() != expected_arity {
            // Construct the args list for the badarity tuple.
            let args_list = args.iter().rev().fold(Term(Repr::Nil), |acc, t| {
                Term(Repr::Cons(Box::new((t.clone(), acc))))
            });
            return Err(dreamvm_error::Exception::badarity_no_interner(
                fun_term.clone(),
                args_list,
            ));
        }

        // External fun (fun_label == u32::MAX) -- `fun M:F/A` reference.
        // BEAM-faithful precedence (Phase 0, task #71): if the MFA is a
        // registered native BIF, dispatch it directly and return; the
        // closure body (if `M.beam` is auto-loaded later) is an
        // `erlang:nif_error(undef)` stub for any C-BIF declaration. Native
        // BIF wins so the boot does not die on the first
        // `fun lists:member/2` invoked through a HO path.
        if closure.fun_label == u32::MAX {
            let bif_table = match self.bif_table.as_ref() {
                Some(b) => Arc::clone(b),
                None => {
                    return Err(dreamvm_error::Exception::badarg_no_interner());
                }
            };
            let mod_name = closure.module.atom().as_str().to_owned();
            let fun_name = closure.function.atom().as_str().to_owned();
            if let Some(bif_ref) = bif_table.lookup(&mod_name, &fun_name, closure.arity) {
                return bif_table.dispatch(bif_ref, args).map(|br| match br {
                    BifReturn::Term(t) => t,
                    BifReturn::Trap(_) => {
                        // apply_fun_inner returns Result<Term, Exception>;
                        // a trapping BIF here cannot route its future out.
                        // Per design doc: external-fun dispatch through
                        // apply_fun_inner is only reachable for funs that
                        // are NOT blocking I/O BIFs (those go through the
                        // CallExt / Apply opcode paths). Trap from here is
                        // architecturally impossible until chunk 5 rewires
                        // the call path.
                        unreachable!(
                            "BIF returned Trap inside apply_fun_inner -- \
                             trapping BIFs must be called via CallExt/Apply, not apply_fun_inner"
                        )
                    }
                    BifReturn::ApplyFunCall { .. } => {
                        // apply_fun_inner runs synchronously; ApplyFunCall
                        // requires the scheduler to park and resume the closure.
                        // This path becomes reachable only after the full
                        // apply_fun_inner flattening (chunk 3 of #54). Until
                        // then, HO BIFs called via apply_fun_inner are the old
                        // recursive dispatch path which does not support parks.
                        unreachable!(
                            "BIF returned ApplyFunCall inside apply_fun_inner -- \
                             HO BIFs must be called via CallExt/Apply after #54 chunk 3"
                        )
                    }
                });
            }
            // Not a native BIF: dispatch into the user module's exported
            // function via the module table. We still need to resolve the
            // target module (closure.module) and find the export by name
            // + arity (no label is encoded in an external fun).
            //
            // Phase 4 iter 51: if the target module isn't in the table yet,
            // try to autoload it via the code server. Required for
            // `&Module.fun/Arity` external funs that target Elixir modules
            // not on the boot path's first-touch sweep (e.g.
            // `&Logger.default_formatter/0` invoked by
            // `Elixir.Logger.App:add_elixir_handler/1` via
            // `Elixir.Keyword:put_new_lazy/3`). The regular dispatch path
            // signals autoload through `signal_autoload`; the apply_fun path
            // calls a helper synchronously and so must drive autoload inline.
            let mut ctx = ctx;
            let target_module = if let Some(home) = self.module.as_ref()
                && home.name == closure.module
            {
                Arc::clone(home)
            } else {
                let from_table = self
                    .module_table
                    .as_ref()
                    .and_then(|mt| mt.get(&closure.module))
                    .map(Arc::clone);
                match from_table {
                    Some(m) => m,
                    None => {
                        let loaded = match ctx.as_deref_mut() {
                            Some(c) => match (c.code_server.as_deref_mut(), c.code_path.as_deref())
                            {
                                (Some(server), Some(path)) => inline_load_module(
                                    server,
                                    path,
                                    c.atom_table,
                                    bif_table.as_ref(),
                                    closure.module.atom(),
                                ),
                                _ => Ok(None),
                            },
                            None => Ok(None),
                        };
                        match loaded {
                            Ok(Some(dm)) => {
                                splice_autoloaded_module(
                                    &mut self.module_table,
                                    ctx.as_deref_mut(),
                                    Arc::clone(&dm),
                                );
                                dm
                            }
                            Ok(None) | Err(()) => {
                                return Err(dreamvm_error::Exception::badfun_no_interner(
                                    fun_term.clone(),
                                ));
                            }
                        }
                    }
                }
            };
            let entry_ip = find_function_entry_ip(&target_module, &closure.function, closure.arity);
            let Some(entry_ip) = entry_ip else {
                // OTP semantics: external fun `fun M:F/A` whose target M.F/A
                // doesn't exist after autoload raises `undef`, not `badfun`.
                return Err(dreamvm_error::Exception::undef_with_mfa_no_interner(
                    Term(Repr::Atom(closure.module.clone())),
                    Term(Repr::Atom(closure.function.clone())),
                    args_list_from_slice(args),
                ));
            };
            // Lay out args. External funs from make_fun3 carry no captured
            // environment so env binding is a no-op.
            for (i, arg) in args.iter().enumerate() {
                self.x_regs[i] = arg.clone();
            }
            // Drive the inner dispatch loop with the same shape the regular
            // closure path uses (the auto-load retry mirrors the existing
            // pattern below; kept local so the regular path stays untouched).
            let saved_ip = self.ip;
            let saved_call_stack_len = self.call_stack.len();
            let saved_y_top = self.y_top;
            self.ip = entry_ip;
            self.call_stack.push(ReturnFrame {
                return_ip: APPLY_FUN_RETURN_SENTINEL,
                return_module: Some(Arc::clone(&target_module)),
                caller_y_top: 0, // sentinel -- y_top restore not reached for this frame
            });
            let result = loop {
                match dispatch_loop::<P>(
                    self,
                    &target_module,
                    &bif_table,
                    ctx.as_deref_mut(),
                    false,
                ) {
                    Err(InterpError::ModuleNotLoaded {
                        module: missing,
                        resume_ip,
                    }) => {
                        let loaded = match ctx.as_deref_mut() {
                            Some(c) => match (c.code_server.as_deref_mut(), c.code_path.as_deref())
                            {
                                (Some(server), Some(path)) => inline_load_module(
                                    server,
                                    path,
                                    c.atom_table,
                                    bif_table.as_ref(),
                                    missing.atom(),
                                ),
                                _ => Ok(None),
                            },
                            None => Ok(None),
                        };
                        match loaded {
                            Ok(Some(dm)) => {
                                splice_autoloaded_module(
                                    &mut self.module_table,
                                    ctx.as_deref_mut(),
                                    Arc::clone(&dm),
                                );
                            }
                            Ok(None) | Err(()) => {
                                self.failed_autoload = Some(missing);
                            }
                        }
                        self.ip = resume_ip;
                        continue;
                    }
                    other => break other,
                }
            };
            self.ip = saved_ip;
            self.call_stack.truncate(saved_call_stack_len);
            self.y_top = saved_y_top;
            return result.map_err(|err| match err {
                InterpError::Exception(exc) => exc,
                other => {
                    let atom = erly_symbols::Atom::from_utf8(
                        format!("apply_fun_interp_fault:{other:?}").as_bytes(),
                    )
                    .unwrap_or_else(|_| {
                        erly_symbols::Atom::from_utf8(b"apply_fun_interp_fault")
                            .expect("valid ASCII atom")
                    });
                    dreamvm_error::Exception::error(Term::atom(atom))
                }
            });
        }

        // Regular closure (fun_label is a real label): resolve module + label.
        //
        // A fun created in module A (closure.module) and invoked from a BIF
        // called by a process whose home module is B must dispatch into A's
        // instruction stream.
        //
        // Strategy:
        //   1. If `closure.module == self.module.name`, the closure was
        //      built in the same module as the process's home; use that
        //      directly (cheap, no table lookup).
        //   2. Otherwise consult `self.module_table` (populated at
        //      dispatch_loop entry from `ProcessBifCtx`).
        //   3. If neither resolves, fall back to `self.module` for
        //      backwards compatibility with the v0.3 same-module path.
        let mut ctx = ctx;
        let bif_table_for_autoload = self.bif_table.as_ref().map(Arc::clone);
        let home_module = self.module.as_ref();
        let module = if let Some(home) = home_module {
            if home.name == closure.module {
                Arc::clone(home)
            } else {
                let from_table = self
                    .module_table
                    .as_ref()
                    .and_then(|mt| mt.get(&closure.module))
                    .map(Arc::clone);
                match from_table {
                    Some(m) => m,
                    None => {
                        // Phase 4 iter 54: closure module not loaded yet --
                        // try autoload before declaring badfun. Mirrors the
                        // external-fun arm above. Required for closures
                        // (regular, label-bearing) whose defining module
                        // hasn't been first-touched by a regular CallExt
                        // before the closure is invoked from a HO BIF.
                        let loaded = match (ctx.as_deref_mut(), bif_table_for_autoload.as_ref()) {
                            (Some(c), Some(bt)) => {
                                match (c.code_server.as_deref_mut(), c.code_path.as_deref()) {
                                    (Some(server), Some(path)) => inline_load_module(
                                        server,
                                        path,
                                        c.atom_table,
                                        bt.as_ref(),
                                        closure.module.atom(),
                                    ),
                                    _ => Ok(None),
                                }
                            }
                            _ => Ok(None),
                        };
                        match loaded {
                            Ok(Some(dm)) => {
                                splice_autoloaded_module(
                                    &mut self.module_table,
                                    ctx.as_deref_mut(),
                                    Arc::clone(&dm),
                                );
                                dm
                            }
                            Ok(None) | Err(()) => {
                                return Err(dreamvm_error::Exception::badfun_no_interner(
                                    fun_term.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        } else {
            // apply_fun called outside dispatch_loop context.
            return Err(dreamvm_error::Exception::badarg_no_interner());
        };

        // Set up X-registers: args in X[0..arity], env in X[arity..arity+num_free].
        for (i, arg) in args.iter().enumerate() {
            self.x_regs[i] = arg.clone();
        }
        for (i, env_term) in closure.env.iter().enumerate() {
            self.x_regs[expected_arity + i] = env_term.clone();
        }

        // Resolve the entry label.
        let entry_ip = module
            .label_offsets
            .get(&Label(closure.fun_label))
            .copied()
            .ok_or_else(|| {
                // Closure has an invalid label -- raise badfun.
                dreamvm_error::Exception::badfun_no_interner(fun_term.clone())
            })?;

        // Save and reset interpreter state for the recursive call.
        let saved_ip = self.ip;
        let saved_call_stack_len = self.call_stack.len();
        let saved_y_top = self.y_top;
        self.ip = entry_ip;

        // Push the apply_fun return-stack barrier so that the inner
        // dispatch_loop's `Return` exits cleanly instead of falling through
        // into the outer caller's bytecode. The closure body executes
        // against a logical call stack of depth 1 (just this sentinel);
        // its final `Return` pops the sentinel and dispatch_loop returns
        // `Ok(x_regs[0])` to the caller (the HO BIF or apply_fun itself).
        //
        // The `return_module` is set to the closure's module so that if
        // dispatch_loop checks `frame.return_module` on pop (it does, for
        // cross-module Return), the cur_module restore is a no-op (we set
        // it to the same module we're already in).
        self.call_stack.push(ReturnFrame {
            return_ip: APPLY_FUN_RETURN_SENTINEL,
            return_module: Some(Arc::clone(&module)),
            caller_y_top: 0, // sentinel -- y_top restore not reached for this frame
        });

        // Obtain a separate BifTable reference for the recursive dispatch.
        // We cannot borrow `self.module` and `bif_table` from two places; the BIF
        // table lives outside the process so we access it via a thread-local.
        // At v0.4 apply_fun only fires from BIF code, which already has a BifTable
        // on its call stack via the `dispatch_loop` that invoked it. We re-use
        // the global BIF table held by the process's `bif_table_ref`.
        //
        // The simple synchronous path: call dispatch_loop recursively. When the
        // closure returns (hits Return with an empty call stack), the inner loop
        // returns with the result in X[0].
        //
        // We need a bif_table here. Store it alongside the module.
        // For v0.4: use the bif_table stored on the process (added below).
        let bif_table = match self.bif_table.as_ref() {
            Some(b) => Arc::clone(b),
            None => {
                return Err(dreamvm_error::Exception::badarg_no_interner());
            }
        };

        // The `ctx` arrives as a concrete `&mut ProcessBifCtx<'_>` (the
        // `BifProcess::Ctx<'_>` GAT), threaded down from the calling HO BIF.
        // It is passed straight into the recursive dispatch loop so funs
        // invoked from HO BIFs (`lists:foreach/2`, `ets:foldl/3`,
        // `maps:fold/3`, etc.) reach `spawn/send/monitor/ets:*/lists:*/maps:*`
        // via the same ctx the caller is holding. No type erasure or raw
        // pointer is needed: the GAT lets layer-5 name the layer-7 context
        // type without spelling it.
        // `preemptible = false`: this nested loop drives a HO-BIF's fun
        // argument. It must not yield mid-flight -- `apply_fun` cannot resume a
        // yielded/parked closure body and would surface the `Yielded` as an
        // interpreter fault. The fun runs to completion within the slot, then
        // the top-level loop honours the reduction boundary at the next op.
        //
        // D1b inline auto-load retry (B1). A non-preemptible nested loop CANNOT
        // do a scheduler round-trip to satisfy an `InterpError::ModuleNotLoaded`
        // signal (the way the top-level slot does), so a cross-module miss in a
        // closure body -- a supervisor child-start fun, a `proc_lib` spawn, a
        // `lists:foreach`/`ets:foldl` fun that first-calls an unloaded module --
        // would otherwise propagate up and be mis-promoted to a synthetic
        // `apply_fun_interp_fault`. Instead, when the inner loop returns
        // `ModuleNotLoaded`, load the module INLINE here (the same synchronous
        // disk read the scheduler's `ensure_module_loaded` performs), splice it
        // into both module tables the inner loop reads, and RE-ENTER the loop at
        // `resume_ip`. The closure-body interpreter state (x_regs, y_stack,
        // call_stack) lives on `self` and is preserved across the return, so the
        // re-entry resumes the body in place. A load failure arms the
        // `failed_autoload` hint so the re-dispatch raises a catchable `undef`
        // (no infinite loop).
        let result = loop {
            match dispatch_loop::<P>(self, &module, &bif_table, ctx.as_deref_mut(), false) {
                Err(InterpError::ModuleNotLoaded {
                    module: missing,
                    resume_ip,
                }) => {
                    // Try to satisfy the miss inline using the threaded ctx's
                    // code server + path. Without a ctx (or its code server),
                    // there is nothing to load against -> undef.
                    let loaded = match ctx.as_deref_mut() {
                        Some(c) => match (c.code_server.as_deref_mut(), c.code_path.as_deref()) {
                            (Some(server), Some(path)) => inline_load_module(
                                server,
                                path,
                                c.atom_table,
                                bif_table.as_ref(),
                                missing.atom(),
                            ),
                            _ => Ok(None),
                        },
                        None => Ok(None),
                    };
                    match loaded {
                        Ok(Some(dm)) => {
                            // Splice into the inner loop's module tables (the
                            // ctx-path reads `ctx.module_table`; the no-ctx path
                            // and closure resolution read `process.module_table`).
                            splice_autoloaded_module(
                                &mut self.module_table,
                                ctx.as_deref_mut(),
                                Arc::clone(&dm),
                            );
                        }
                        Ok(None) | Err(()) => {
                            // Unresolvable / failed load: arm the undef-on-retry
                            // hint so the re-dispatch raises undef through the
                            // closure body's own catch machinery.
                            self.failed_autoload = Some(missing);
                        }
                    }
                    // Resume the closure body at the missed call. `resume_ip` is
                    // that call instruction; `process.dispatch_module` was
                    // persisted by `signal_autoload!` so the re-entered loop
                    // restores `cur_module` to the (possibly cross-module)
                    // callee's caller frame -- we do NOT take it here, the loop's
                    // own entry does. The closure-body register/stack state is
                    // preserved on `self` across the return.
                    self.ip = resume_ip;
                    continue;
                }
                other => break other,
            }
        };

        // Restore interpreter state after the recursive call.
        // Restore y_top (the watermark) without truncating y_stack, so any
        // data preserved by inner-catch frames stays latent in the buffer.
        self.ip = saved_ip;
        self.call_stack.truncate(saved_call_stack_len);
        self.y_top = saved_y_top;

        result.map_err(|interp_err| match interp_err {
            InterpError::Exception(exc) => exc,
            other => {
                // Interpreter faults from inside apply_fun: promote to error.
                //
                // Note: as of G1f, WaitingForMessage from inside apply_fun is
                // still treated as a fault here. A closure body that parks on
                // receive is a real substrate gap (the BIF state would need to
                // be saved to resume); for v0.4 the supervisor / gen_server
                // path no longer reaches here because exception unwinding
                // respects the APPLY_FUN_RETURN_SENTINEL barrier (see
                // `raise_exception`). Closures that genuinely park inside
                // HO BIFs remain a v0.5+ concern. `ModuleNotLoaded` is handled
                // by the inline-load retry above and never reaches here.
                let atom = erly_symbols::Atom::from_utf8(
                    format!("apply_fun_interp_fault:{other:?}").as_bytes(),
                )
                .unwrap_or_else(|_| {
                    erly_symbols::Atom::from_utf8(b"apply_fun_interp_fault")
                        .expect("valid ASCII atom")
                });
                dreamvm_error::Exception::error(Term::atom(atom))
            }
        })
    }
}

/// Splice a freshly-loaded module into a process/ctx `module_table` snapshot
/// (D1b). The table is an `Arc<HashMap>` shared snapshot; we clone-on-write a
/// new map with the module added and replace the `Arc`, so the next dispatch
/// loop iteration resolves the now-loaded module. A `None` table is left `None`
/// (the inner loop falls back to other resolution paths).
fn splice_module_table(
    table: &mut Option<Arc<std::collections::HashMap<AtomIndex, Arc<DreamModule>>>>,
    module: Arc<DreamModule>,
) {
    let mut map = match table.as_ref() {
        Some(existing) => (**existing).clone(),
        None => std::collections::HashMap::new(),
    };
    map.insert(module.name.clone(), module);
    *table = Some(Arc::new(map));
}

/// Splice `dm` into the running slot's `ctx.module_table` *and* record it
/// for the slot-end drain into `Scheduler::module_table`. Combined helper
/// for the `code:ensure_loaded` / `code:load_file` intercept arms (and
/// future `code:atomic_load` / equivalents): keeps the two-step contract
/// in one place so a new `code:*` intercept can't accidentally do one
/// without the other.
///
/// Without the splice, same-slot dispatch (a subsequent `CallExt` to the
/// freshly-loaded module) would miss `ctx.module_table` and trip an extra
/// autoload roundtrip. Without the `loaded_modules` push, the next slot's
/// `ctx` would not see the module either (the scheduler drains
/// `loaded_modules` into `Scheduler::module_table` at slot end; without
/// the drain, a cross-slot first-touch re-autoloads). The empirical-loop
/// has surfaced both shapes; the helper documents the contract.
fn splice_and_track_loaded(ctx: &mut ProcessBifCtx<'_>, dm: Arc<DreamModule>) {
    splice_module_table(&mut ctx.module_table, Arc::clone(&dm));
    // Register exports on the per-Scheduler `function_exported?/3` lookup
    // table immediately, so a same-slot caller chain that does
    // `Code.ensure_loaded?(Mod) -> function_exported?(Mod, F, A)`
    // (Phoenix.Endpoint.Supervisor.apply_or_ignore uses exactly this shape)
    // sees the freshly-loaded module's exports before the slot ends. The
    // canonical registration in `Scheduler::register_module` (called when
    // the scheduler drains `ctx.loaded_modules` at slot end) still runs
    // for cross-slot consumers, but mid-slot we need this hook too --
    // without it, `function_exported?` returned `false` on the just-
    // loaded `Phoenix.LiveView.Socket:child_spec/1` and Phoenix silently
    // filtered the socket child_spec out of the supervision tree, which
    // left `endpoint.config({:socket, _})` returning nil and the WS
    // channel-join chain raised ArgumentError -> early EOF.
    if let Some(lookup) = ctx.table.export_lookup() {
        let module_atom = dm.name.atom().clone();
        let exports: Vec<(erly_symbols::Atom, u32)> = dm
            .metadata
            .exports
            .iter()
            .map(|(f, a)| (f.atom().clone(), *a))
            .collect();
        lookup.register_module_exports(&module_atom, &exports);
    }
    ctx.loaded_modules.push(dm);
}

/// Splice a freshly-autoloaded module into the running process's
/// `module_table` snapshot *and* (when a dispatch ctx is available) into
/// the ctx via [`splice_and_track_loaded`]. The autoload-during-dispatch
/// paths produce a loaded module that all subsequent code must see;
/// uniform contract with the explicit `code:ensure_loaded` arm avoids
/// stale-cache divergence between the two autoload routes.
fn splice_autoloaded_module(
    self_module_table: &mut Option<Arc<std::collections::HashMap<AtomIndex, Arc<DreamModule>>>>,
    ctx: Option<&mut ProcessBifCtx<'_>>,
    dm: Arc<DreamModule>,
) {
    splice_module_table(self_module_table, Arc::clone(&dm));
    if let Some(c) = ctx {
        splice_and_track_loaded(c, dm);
    }
}

/// Reduction cost for `erlang:apply/2`.
///
/// OTP charges roughly the same as other simple BIFs (`bif.c` `apply_2`
/// uses the default reduction increment for a BIF call). The intercept
/// before iter 36 didn't charge any reductions, which is a divergence
/// from OTP -- a tight loop of `apply(F, [])` would consume zero
/// reductions and never yield. Five lines up with the cost of
/// `erlang:apply/3` and the lists HO BIFs.
const APPLY2_COST: u32 = 5;

/// The result of validating and preparing an `erlang:apply/2` call.
///
/// Both the CallExt and CallExtOnly paths share the same validation +
/// argument layout + closure-module resolution; they differ only in
/// whether they push a return frame (CallExt -- non-tail) or tail-call
/// directly (CallExtOnly).
///
/// ## Iter 39: external-fun -> BIF priority
///
/// For an external fun (`closure.fun_label == u32::MAX`) whose `(module,
/// function, arity)` maps to a registered native BIF, the Phase 0
/// BEAM-faithful BIF priority (task #71) dictates that the native body
/// wins over the user module's auto-loaded `.beam` body (which for C-BIF
/// declarations is just an `erlang:nif_error(undef)` stub). The
/// [`BifResult`](Self::BifResult) variant carries the already-dispatched
/// BIF result so the call sites can write it into `x_regs[0]` (CallExt)
/// or tail-return it (CallExtOnly) without ever swapping `cur_module`.
///
/// The regular fast path lands in [`UserCall`](Self::UserCall): args +
/// captured env laid into `process.x_regs[0..arity+env]`, reductions
/// charged, target module + entry IP resolved.
enum Apply2Setup {
    /// Dispatch into a user-module closure body. The caller swaps
    /// `cur_module` to `target_module`, sets `process.ip = entry_ip`,
    /// and (CallExt only) pushes a return frame.
    ///
    /// `trace_dispatch` is emitted inside `prepare_apply2_dispatch` before
    /// returning this variant, so the caller needs no MFA fields here.
    UserCall {
        /// The module hosting the closure body.
        target_module: Arc<DreamModule>,
        /// The bytecode entry IP for the closure body.
        entry_ip: usize,
    },
    /// External fun targeted a registered native BIF; the BIF has already
    /// been dispatched against `args` (read from x_regs before being
    /// overwritten with env). The caller writes `value` into `x_regs[0]`
    /// and advances IP (CallExt) or tail-returns (CallExtOnly).
    /// `Err(exc)` means the BIF raised; the caller propagates as
    /// `InterpError::Exception(exc)`.
    ///
    /// `trace_dispatch` is emitted inside `prepare_apply2_dispatch` before
    /// returning this variant, so the caller needs no MFA fields here.
    BifResult {
        /// The BIF's return value (wrapped in `BifReturn::Term`), or its raised
        /// exception. Changed from `Result<Term, Exception>` in chunk 1 of the
        /// trap-state-on-process refactor so the Trap variant is preserved if a
        /// future BIF emits it (chunk 3 wires the interpreter to extract and
        /// install the future; chunk 1 arms the unreachable! guard).
        value: Result<BifReturn, Exception>,
    },
    /// The closure's defining module isn't loaded yet. The caller's
    /// arm signals autoload via `signal_autoload` so the dispatcher's
    /// outer loop loads the module and re-executes the CallExt /
    /// CallExtOnly arm. Closes the iter-54 gap where `apply(F, [...])`
    /// on a closure whose defining module hadn't been first-touched
    /// raised `badfun` instead of autoloading.
    AutoloadNeeded {
        /// The closure's defining module.
        target_module: AtomIndex,
        /// The closure's function name (for the autoload trace + the
        /// undef MFA shape).
        target_function: AtomIndex,
        /// The effective arity.
        eff_arity: u32,
    },
}

/// Validate and prepare the dispatch for an `erlang:apply(Fun, Args)`
/// intercept. Iter-36 dedup of the previously-duplicated apply/2 bodies in
/// the CallExt and CallExtOnly arms. Adds reduction charging at the same
/// time (closing iter-36's "apply/2 didn't charge reductions" gap).
///
/// On success, returns the dispatch setup with args+env already laid into
/// `process.x_regs` and reductions charged. The caller chooses the return
/// semantics: CallExt pushes a `ReturnFrame { return_ip: ip+1, ... }`
/// before swapping `cur_module`; CallExtOnly just swaps.
///
/// Errors are propagated via `Result` and re-raised by the caller (the
/// `raise_exc!` macro expands to `continue` and cannot be used from a
/// helper). Failure modes:
/// - non-fun `Fun` -> `error:{badfun, Fun}`
/// - improper-list `Args` -> `error:badarg`
/// - arity mismatch -> `error:{badarity, {Fun, Args}}`
/// - external fun's module not loaded, or `M:F/A` export missing ->
///   `error:{badfun, Fun}`
/// - local closure's defining module not loaded -> `error:{badfun, Fun}`
fn prepare_apply2_dispatch<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    proc_ctx: Option<&ProcessBifCtx<'_>>,
    cur_module: &Arc<DreamModule>,
    bif_table: &dreamvm_bif_erlang::BifTable,
    trace_label: &str,
) -> Result<Apply2Setup, Exception> {
    let apply_fun = process.x_regs[0].clone();
    let apply_a = process.x_regs[1].clone();

    let closure = match &apply_fun.0 {
        Repr::Fun(f) => f.as_ref().clone(),
        _ => return Err(dreamvm_error::Exception::badfun_no_interner(apply_fun)),
    };

    // Expand the args list; a non-proper list is badarg.
    let mut expanded: Vec<Term> = Vec::new();
    {
        let mut cur_arg = &apply_a;
        loop {
            match &cur_arg.0 {
                Repr::Nil => break,
                Repr::Cons(pair) => {
                    expanded.push(pair.0.clone());
                    cur_arg = &pair.1;
                }
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
    }
    let eff_arity = expanded.len() as u32;
    if closure.arity != eff_arity {
        return Err(dreamvm_error::Exception::badarity_no_interner(
            apply_fun, apply_a,
        ));
    }

    // Iter 39: external-fun -> BIF priority (Phase 0 task #71 BEAM-faithful
    // BIF rule). If the external fun's M:F/A targets a registered native
    // BIF, dispatch the BIF here -- BEFORE the module_table lookup that
    // would otherwise route into the auto-loaded user-module body. For
    // C-BIF declarations that body is `erlang:nif_error(undef)`, so without
    // this check `fun erlang:atom_to_list/1` invoked via `erlang:apply/2`
    // would surface as undef rather than executing the native BIF. The
    // dispatch consumes `args` BEFORE we overwrite x_regs with env (env is
    // empty for external funs anyway, but staying disciplined keeps the
    // shape correct should that change). Returns BifResult so the call
    // sites skip the cur_module swap and reduction-charge step. Mirrors
    // the same priority `apply_fun_inner` already does in its external-fun
    // arm and the regular CallExt / CallExtOnly arms do at top level.
    if closure.fun_label == u32::MAX
        && let Some(bif_ref) = bif_table.lookup(
            closure.module.atom().as_str(),
            closure.function.atom().as_str(),
            eff_arity,
        )
    {
        let value = bif_table.dispatch(bif_ref, &expanded);
        process.charge_reductions(APPLY2_COST);
        // Trace only when a subscriber has enabled the target+level; the
        // `as_str()` borrows are free but we gate them here to make the
        // policy explicit.
        if tracing::enabled!(target: "dreamvm_interp::dispatch", tracing::Level::TRACE) {
            trace_dispatch(
                trace_label,
                closure.module.atom().as_str(),
                closure.function.atom().as_str(),
                eff_arity,
                DispatchOutcome::Bif,
            );
        }
        return Ok(Apply2Setup::BifResult { value });
    }

    // Lay out args + env into x_regs (the `call_fun` calling convention).
    let arity_usize = eff_arity as usize;
    let needed = arity_usize + closure.env.len();
    if needed > process.x_regs.len() {
        process.x_regs.resize(needed, Term(Repr::Nil));
    }
    for (i, arg) in expanded.into_iter().enumerate() {
        process.x_regs[i] = arg;
    }
    for (i, env_t) in closure.env.iter().enumerate() {
        process.x_regs[arity_usize + i] = env_t.clone();
    }

    let (target_module, entry_ip) = if closure.fun_label == u32::MAX {
        // External fun (make_fun/3 form): closure.module:closure.function/arity
        // is the callable target -- look it up by name in the module table.
        // (BIF priority was checked above; reaching here means the MFA is
        // not a registered native BIF, so it must be a user-module export.)
        let target = proc_ctx
            .and_then(|ctx| ctx.module_table.as_ref())
            .and_then(|mt| mt.get(&closure.module).cloned());
        let Some(target) = target else {
            // Iter 54: target module not loaded -- signal autoload to the
            // caller so the dispatcher's outer loop loads it and re-runs
            // the CallExt arm.
            return Ok(Apply2Setup::AutoloadNeeded {
                target_module: closure.module.clone(),
                target_function: closure.function.clone(),
                eff_arity,
            });
        };
        let entry =
            find_function_entry_ip(&target, &closure.function, eff_arity).ok_or_else(|| {
                // OTP semantics: `fun M:F/A` invoked when M.F/A doesn't exist
                // raises `undef`, not `badfun`. The autoload check above
                // already gave the loader a chance to fetch M; reaching here
                // means M is loaded but the F/A export is missing.
                // Args have already been laid into x_regs[0..eff_arity] above.
                let end = (eff_arity as usize).min(process.x_regs.len());
                dreamvm_error::Exception::undef_with_mfa_no_interner(
                    Term(Repr::Atom(closure.module.clone())),
                    Term(Repr::Atom(closure.function.clone())),
                    args_list_from_slice(&process.x_regs[..end]),
                )
            })?;
        (target, entry)
    } else {
        // Regular closure: resolve the closure's defining module via
        // ctx.module_table (with process.module_table fallback for the
        // non-scheduler call paths). Iter 32 surface: erlang:apply/2 in
        // erlang.beam tail-calling a closure built in another module --
        // `cur_module` is the wrong instruction stream.
        let target_mod_opt: Option<Arc<DreamModule>> = if closure.module == cur_module.name {
            Some(Arc::clone(cur_module))
        } else {
            proc_ctx
                .and_then(|ctx| ctx.module_table.as_ref())
                .and_then(|mt| mt.get(&closure.module))
                .or_else(|| {
                    process
                        .module_table
                        .as_ref()
                        .and_then(|mt| mt.get(&closure.module))
                })
                .map(Arc::clone)
        };
        let target_mod: Arc<DreamModule> = match target_mod_opt {
            Some(m) => m,
            None => {
                // Iter 54: regular closure's module not loaded yet --
                // signal autoload.
                return Ok(Apply2Setup::AutoloadNeeded {
                    target_module: closure.module.clone(),
                    target_function: closure.function.clone(),
                    eff_arity,
                });
            }
        };
        let entry_ip = target_mod
            .label_offsets
            .get(&Label(closure.fun_label))
            .copied()
            .ok_or_else(|| dreamvm_error::Exception::badfun_no_interner(apply_fun))?;
        (target_mod, entry_ip)
    };

    process.charge_reductions(APPLY2_COST);

    // Trace only when a subscriber has enabled the target+level.
    if tracing::enabled!(target: "dreamvm_interp::dispatch", tracing::Level::TRACE) {
        trace_dispatch(
            trace_label,
            closure.module.atom().as_str(),
            closure.function.atom().as_str(),
            eff_arity,
            DispatchOutcome::UserModule,
        );
    }

    Ok(Apply2Setup::UserCall {
        target_module,
        entry_ip,
    })
}

// ---------------------------------------------------------------------------
// Dispatcher<P>
// ---------------------------------------------------------------------------

/// Per-slot bytecode dispatcher, generic over [`SchedulingPolicy`].
///
/// At Stage 1 (iter 42) this holds the mutable execution context for one
/// scheduler slot so the giant opcode match can live in [`dispatch_instr`]
/// without threading every field as a function argument. Stage 2 will
/// extract per-opcode helpers; the public surface (`new` / `with_preemptible`
/// / `run`) is the stable API the scheduler and tests see.
///
/// [`dispatch_instr`]: Dispatcher::dispatch_instr
pub struct Dispatcher<'a, 'ctx, P: SchedulingPolicy> {
    process: &'a mut ProcessImpl<P>,
    cur_module: Arc<DreamModule>,
    bif_table: &'a dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&'a mut ProcessBifCtx<'ctx>>,
    preemptible: bool,
    /// RAII guard for the dispatch-trace pid thread-local. Dropped after
    /// every other field on `Dispatcher` -- struct fields drop in
    /// declaration order, so listing this last means it tears down last,
    /// restoring the prior trace-pid only after any side effects from
    /// trailing dispatcher state are done. The leading underscore tells
    /// the borrow checker we hold it solely for `Drop`.
    _trace_pid_guard: TracePidGuard,
}

impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    /// Create a new dispatcher for one scheduler slot.
    ///
    /// Performs the dispatch_loop prologue: restores `cur_module` from
    /// `process.dispatch_module` (resume after park) or clones the entry
    /// module (fresh entry), populates `process.module` / `bif_table` /
    /// `module_table`, and sets the dispatch-trace pid thread-local.
    pub fn new(
        process: &'a mut ProcessImpl<P>,
        module: &DreamModule,
        bif_table: &'a dreamvm_bif_erlang::BifTable,
        proc_ctx: Option<&'a mut ProcessBifCtx<'ctx>>,
    ) -> Self {
        let cur_module: Arc<DreamModule> = match process.dispatch_module.take() {
            Some(saved) => saved,
            None => Arc::new(module.clone()),
        };

        process
            .module
            .get_or_insert_with(|| Arc::clone(&cur_module));
        process
            .bif_table
            .get_or_insert_with(|| Arc::new(bif_table.clone()));
        if let Some(ctx) = proc_ctx.as_ref()
            && let Some(mt) = ctx.module_table.as_ref()
        {
            // Only bump the refcount when the process's cached pointer differs
            // from the scheduler's current snapshot. On steady-state slots the
            // Arc pointer is stable (modules load rarely), so this turns the
            // unconditional per-slot atomic increment into a pointer compare.
            if !process
                .module_table
                .as_ref()
                .is_some_and(|existing| Arc::ptr_eq(existing, mt))
            {
                process.module_table = Some(Arc::clone(mt));
            }
        }

        let trace_pid_guard = TracePidGuard::install(process.pid.0.id() as u64);

        Self {
            process,
            cur_module,
            bif_table,
            proc_ctx,
            preemptible: true,
            _trace_pid_guard: trace_pid_guard,
        }
    }

    /// Builder: set whether this slot is preemptible (reduction-boundary yield).
    ///
    /// Defaults to `true`. Pass `false` for the `run` / `call_function` /
    /// `apply_fun` recursive paths that must run to completion.
    pub fn with_preemptible(mut self, preemptible: bool) -> Self {
        self.preemptible = preemptible;
        self
    }

    /// Run the dispatch trampoline until the process halts, parks, or yields.
    ///
    /// **Slot-entry exception drain**: before executing any instruction, consume
    /// a pending `process.exception` (if present) and route it through the normal
    /// `raise_exception` path. This is the consumer that the scheduler's
    /// trap-resume path relies on: when a blocking I/O BIF's future resolves with
    /// `Err(exc)`, `resume_completed_traps` writes the exception onto
    /// `process.exception` and re-enqueues the process; the next slot's
    /// `run()` entry picks it up here.
    ///
    /// The `#[bif]`-generated pool wrappers call `BifProcess::set_exception` on
    /// the same field when the pool/JIT dispatch path is active; that path is not
    /// yet wired into the interpreter (BifTable still routes through the shim),
    /// but the slot-entry drain is already correct for it when it lands.
    pub fn run(mut self) -> Result<Term, InterpError> {
        // Drain any exception that was stashed on the process before this slot
        // started (e.g. by `resume_completed_traps` when a trap future resolved
        // with Err). Route it through `raise_exception` so catch/try frames are
        // consulted before the exception propagates to the scheduler.
        if let Some(exc) = self.process.exception.take() {
            let cur = &*self.cur_module;
            match raise_exception(self.process, cur, exc) {
                Ok((handler_ip, handler_mod)) => {
                    self.cur_module = handler_mod;
                    self.process.ip = handler_ip;
                }
                Err(e) => {
                    self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                    return Err(e);
                }
            }
        }
        loop {
            let module_arc = Arc::clone(&self.cur_module);
            let instr = match module_arc.instructions.get(self.process.ip) {
                Some(i) => i,
                None => {
                    return Err(InterpError::InstructionPointerOutOfRange {
                        ip: self.process.ip,
                        module: module_arc.name.atom().as_str().to_owned(),
                    });
                }
            };

            let cost = P::CostModel::cost(instr);
            self.process.fcalls = self.process.fcalls.saturating_sub(cost as i32);

            if self.preemptible
                && P::ALLOW_PREEMPTION
                && P::YieldStrategy::should_yield(self.process.fcalls)
            {
                if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                    let caller_erl_pid = self.process.pid.inner().clone();
                    drain_signals(ctx, &caller_erl_pid)?;
                }
                self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                return Err(InterpError::Yielded {
                    resume_ip: self.process.ip,
                });
            }

            let module: &DreamModule = &module_arc;
            match self.dispatch_instr(instr, module) {
                Ok(DispatchStep::Continue) => continue,
                Ok(step) => return self.finalize_step(step),
                Err(InterpError::Exception(exc)) => {
                    let cur = &*self.cur_module;
                    match raise_exception(self.process, cur, exc) {
                        Ok((handler_ip, handler_mod)) => {
                            self.cur_module = handler_mod;
                            self.process.ip = handler_ip;
                            continue;
                        }
                        Err(e) => {
                            // Record the live cur_module so a downstream
                            // fault panic prints the right module (not a
                            // stale dispatch_module from an earlier yield).
                            self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                            return Err(e);
                        }
                    }
                }
                Err(e) => {
                    self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                    return Err(e);
                }
            }
        }
    }

    /// Map a terminal `DispatchStep` to the matching `Result`.
    fn finalize_step(&mut self, step: DispatchStep) -> Result<Term, InterpError> {
        match step {
            DispatchStep::Continue => {
                unreachable!("finalize_step called with Continue")
            }
            DispatchStep::Halt(term) => Ok(term),
            DispatchStep::Yield { resume_ip } => {
                self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                Err(InterpError::Yielded { resume_ip })
            }
            DispatchStep::Wait { resume_ip } => {
                self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                Err(InterpError::WaitingForMessage { resume_ip })
            }
            DispatchStep::WaitTimeout {
                resume_ip,
                timeout_ip,
                timeout_ms,
            } => {
                self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                Err(InterpError::WaitingForTimeout {
                    resume_ip,
                    timeout_ip,
                    timeout_ms,
                })
            }
            DispatchStep::Hibernate {
                resume_ip,
                resume_args,
            } => {
                // do_hibernate3 already set process.dispatch_module; no save needed.
                Err(InterpError::Hibernate {
                    resume_ip,
                    resume_args,
                })
            }
            DispatchStep::ModuleNotLoaded { module, resume_ip } => {
                self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
                Err(InterpError::ModuleNotLoaded { module, resume_ip })
            }
        }
    }

    /// Pop the call stack for a tail exit (tail call whose result is in X[0]).
    ///
    /// Returns `Err(InterpError::ApplyFunSentinelHit)` when the sentinel frame
    /// is popped with `!pending_apply_fun.is_empty()` -- the closure body finished
    /// inside an HO BIF iteration. The scheduler calls the HO BIF resume hook.
    fn tail_return_step(&mut self) -> Result<DispatchStep, InterpError> {
        match self.process.call_stack.pop() {
            Some(frame) => {
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                    if !self.process.pending_apply_fun.is_empty() {
                        let closure_result = self.process.x_regs[0].clone();
                        return self.handle_sentinel_with_pending_apply_fun(closure_result);
                    }
                    return Ok(DispatchStep::Halt(self.process.x_regs[0].clone()));
                }
                tracing::trace!(
                    target: "dreamvm_interp::tail_return",
                    pid = self.process.pid.0.id(),
                    from = self.cur_module.name.atom().as_str(),
                    to_ip = frame.return_ip,
                    to_mod = frame.return_module.as_ref().map(|m| m.name.atom().as_str()),
                    "tail_return",
                );
                self.process.ip = frame.return_ip;
                // Mirror op_return: restore the caller's y_top so that the
                // caller's Y-frame is intact after a tail-BIF return.
                self.process.y_top = frame.caller_y_top;
                if let Some(caller_module) = frame.return_module {
                    self.cur_module = caller_module;
                }
                Ok(DispatchStep::Continue)
            }
            None => Ok(DispatchStep::Halt(self.process.x_regs[0].clone())),
        }
    }

    /// Signal the D1b auto-load hook for a cross-module miss.
    fn signal_autoload(
        &mut self,
        site: &'static str,
        target_module: AtomIndex,
        function_atom: AtomIndex,
        arity: u32,
        args_or_arity: Term,
        autoload_possible: bool,
    ) -> Result<DispatchStep, InterpError> {
        let function_name: &str = function_atom.atom().as_str();
        if !autoload_possible || self.process.autoload_already_failed(&target_module) {
            trace_dispatch(
                site,
                target_module.atom().as_str(),
                function_name,
                arity,
                DispatchOutcome::Undef,
            );
            let _ = args_or_arity;
            // OTP `build_stacktrace` uses the actual args list for the top undef
            // frame (not the integer arity). Build it from x_regs[0..arity] so
            // OTP patterns like `{error, undef, [{Mod, check_config, [Config], _}|_]}`
            // (in `logger_server:check_formatter`) match correctly.
            let exc = Exception::undef_with_mfa_no_interner(
                Term(Repr::Atom(target_module.clone())),
                Term(Repr::Atom(function_atom.clone())),
                self.args_list_for_undef(arity),
            );
            return Err(InterpError::Exception(exc));
        }
        trace_dispatch(
            site,
            target_module.atom().as_str(),
            function_name,
            arity,
            DispatchOutcome::Autoload,
        );
        self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
        Ok(DispatchStep::ModuleNotLoaded {
            module: target_module,
            resume_ip: self.process.ip,
        })
    }

    /// Build an OTP-faithful args list term from `x_regs[0..arity]`.
    ///
    /// Delegates to the free function `args_list_from_slice` so the same logic
    /// is reachable from non-`&mut self` contexts (e.g. `prepare_apply2_dispatch`).
    fn args_list_for_undef(&self, arity: u32) -> Term {
        let end = (arity as usize).min(self.process.x_regs.len());
        args_list_from_slice(&self.process.x_regs[..end])
    }

    /// Commit a float-arithmetic result to `dst`, raising `badarith` if not finite.
    fn float_op_result(&mut self, dst: FReg, value: f64) -> Result<DispatchStep, InterpError> {
        if value.is_finite() {
            write_freg(self.process, dst, value);
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        } else {
            let exc = Exception::badarith_no_interner();
            Err(InterpError::Exception(exc))
        }
    }

    /// Dispatch a single instruction, returning the step outcome.
    ///
    /// After iter 42 Stage 2 each arm is a one-liner that delegates to an
    /// `op_*` method on `&mut self`. The per-opcode methods give Stage 3 and
    /// downstream iters (e.g. iter 43's per-arm trace knobs on `Allocate` /
    /// `InitYregs` / `RecvMarkerReserve` / `Move` / `Line` in the on_load
    /// worker) a dedicated place to hang opcode-specific instrumentation
    /// without growing the dispatcher itself.
    fn dispatch_instr(
        &mut self,
        instr: &Instruction,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        // The opcode arms access self.process / self.proc_ctx / self.bif_table /
        // self.cur_module directly. Rust's disjoint-field-borrow rule keeps the
        // simultaneous &mut self.process + &self.cur_module patterns working in
        // the per-arm bodies. Helper-method calls (raise_exc-equivalent return,
        // self.signal_autoload, self.tail_return_step, self.float_op_result) take
        // &mut self, so the rebound-locals shape of the original dispatch_loop
        // would have collided with them; this direct-self shape lets Stage 2
        // hoist per-opcode arms into their own &mut self methods one at a time
        // with no further textual churn.

        match instr {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::NifStart
            | Instruction::OnLoad => self.op_marker(module),

            Instruction::FuncInfo {
                module: fi_module,
                function: fi_function,
                arity: fi_arity,
            } => self.op_func_info(fi_module, fi_function, fi_arity, module),

            Instruction::Move { src, dst } => self.op_move(src, dst, module),

            Instruction::Return => self.op_return(module),

            Instruction::Call { arity, label } => self.op_call(arity, label, module),

            Instruction::CallOnly { arity, label } => self.op_call_only(arity, label, module),

            Instruction::CallExt { arity, dest } => self.op_call_ext(arity, dest, module),

            Instruction::CallExtOnly { arity, dest } => self.op_call_ext_only(arity, dest, module),

            Instruction::Allocate { stack_need, .. } => self.op_allocate(stack_need, module),

            Instruction::Deallocate { n } => self.op_deallocate(n, module),

            Instruction::IsEqExact { fail, a, b } => self.op_is_eq_exact(fail, a, b, module),

            Instruction::IsGe { fail, a, b } => self.op_is_ge(fail, a, b, module),

            Instruction::IsLt { fail, a, b } => self.op_is_lt(fail, a, b, module),

            Instruction::IsInteger { fail, src } => self.op_is_integer(fail, src, module),

            Instruction::IsAtom { fail, src } => self.op_is_atom(fail, src, module),

            Instruction::GcBif2 {
                fail,
                bif,
                a,
                b,
                dst,
                ..
            } => self.op_gc_bif2(fail, bif, a, b, dst, module),

            Instruction::GcBif1 {
                fail, bif, a, dst, ..
            } => self.op_gc_bif1(fail, bif, a, dst, module),

            Instruction::GcBif3 {
                fail,
                bif,
                a,
                b,
                c,
                dst,
                ..
            } => self.op_gc_bif3(fail, bif, a, b, c, dst, module),

            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => self.op_bif2(fail, bif, a, b, dst, module),

            Instruction::Bif1 { fail, bif, a, dst } => self.op_bif1(fail, bif, a, dst, module),

            Instruction::Bif3 {
                fail,
                bif,
                a,
                b,
                c,
                dst,
            } => self.op_bif3(fail, bif, a, b, c, dst, module),

            Instruction::Fconv { src, dst } => self.op_fconv(src, dst, module),

            Instruction::FmoveToFReg { src, dst } => self.op_fmove_to_f_reg(src, dst, module),

            Instruction::FmoveFromFReg { src, dst } => self.op_fmove_from_f_reg(src, dst, module),

            Instruction::Fadd { a, b, dst, .. } => self.op_fadd(a, b, dst, module),
            Instruction::Fsub { a, b, dst, .. } => self.op_fsub(a, b, dst, module),
            Instruction::Fmul { a, b, dst, .. } => self.op_fmul(a, b, dst, module),
            Instruction::Fdiv { a, b, dst, .. } => self.op_fdiv(a, b, dst, module),

            Instruction::Fnegate { src, dst, .. } => self.op_fnegate(src, dst, module),

            Instruction::Bif0 { dest, dst } => self.op_bif0(dest, dst, module),

            Instruction::SelectVal { src, fail, cases } => {
                self.op_select_val(src, fail, cases, module)
            }

            Instruction::PutList { head, tail, dst } => self.op_put_list(head, tail, dst, module),

            Instruction::PutTuple { dst, elements } => self.op_put_tuple(dst, elements, module),

            Instruction::GetTupleElement { src, index, dst } => {
                self.op_get_tuple_element(src, index, dst, module)
            }

            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => self.op_is_tagged_tuple(fail, src, arity, tag, module),

            Instruction::IsPid { fail, src } => self.op_is_pid(fail, src, module),

            Instruction::IsList { fail, src } => self.op_is_list(fail, src, module),

            Instruction::IsNil { fail, src } => self.op_is_nil(fail, src, module),

            Instruction::IsAnyNativeRecord { fail, src } => {
                self.op_is_any_native_record(fail, src, module)
            }

            Instruction::IsNativeRecord { fail, rec, .. } => {
                self.op_is_native_record(fail, rec, module)
            }

            Instruction::GetRecordElements { fail, rec } => {
                self.op_get_record_elements(fail, rec, module)
            }

            Instruction::IsRecordAccessible { fail, rec, .. } => {
                self.op_is_record_accessible(fail, rec, module)
            }

            Instruction::GetRecordField { fail, rec, .. } => {
                self.op_get_record_field(fail, rec, module)
            }

            Instruction::Swap { a, b } => self.op_swap(a, b, module),

            Instruction::TestHeap { .. } => self.op_test_heap(module),

            Instruction::InitYregs { regs } => self.op_init_yregs(regs, module),

            Instruction::Send => self.op_send(module),

            Instruction::LoopRec { fail, dst } => self.op_loop_rec(fail, dst, module),

            Instruction::LoopRecEnd { start } => self.op_loop_rec_end(start, module),

            Instruction::RemoveMessage => self.op_remove_message(module),

            Instruction::Wait { start } => self.op_wait(start, module),

            Instruction::Jump { label } => self.op_jump(label, module),

            Instruction::CaseEnd { src } => self.op_case_end(src, module),

            Instruction::GetHd { src, dst } => self.op_get_hd(src, dst, module),

            Instruction::GetTl { src, dst } => self.op_get_tl(src, dst, module),

            Instruction::GetList { src, hd, tl } => self.op_get_list(src, hd, tl, module),

            Instruction::GetMapElements { fail, src, pairs } => {
                self.op_get_map_elements(fail, src, pairs, module)
            }

            Instruction::HasMapFields { fail, src, keys } => {
                self.op_has_map_fields(fail, src, keys, module)
            }

            Instruction::PutMapAssoc {
                fail,
                src,
                dst,
                pairs,
            } => self.op_put_map_assoc(fail, src, dst, pairs, module),

            Instruction::PutMapExact {
                fail,
                src,
                dst,
                pairs,
            } => self.op_put_map_exact(fail, src, dst, pairs, module),

            Instruction::IsMap { fail, src } => self.op_is_map(fail, src, module),

            Instruction::IsTuple { fail, src } => self.op_is_tuple(fail, src, module),

            Instruction::SelectTupleArity { src, fail, cases } => {
                self.op_select_tuple_arity(src, fail, cases, module)
            }

            Instruction::Trim { words, .. } => self.op_trim(words, module),

            Instruction::UpdateRecord {
                size,
                src,
                dst,
                updates,
            } => self.op_update_record(size, src, dst, updates, module),

            Instruction::WaitTimeout { start, timeout } => {
                self.op_wait_timeout(start, timeout, module)
            }

            Instruction::Timeout => self.op_timeout(module),

            Instruction::IsNonemptyList { fail, src } => {
                self.op_is_nonempty_list(fail, src, module)
            }

            Instruction::BadRecord { src } => self.op_bad_record(src, module),

            Instruction::Catch { y, fail } => self.op_catch(y, fail, module),

            Instruction::CatchEnd { y } => self.op_catch_end(y, module),

            Instruction::Try { y, fail } => self.op_try(y, fail, module),

            Instruction::TryCase { y } => self.op_try_case(y, module),

            Instruction::TryEnd { y } => self.op_try_end(y, module),

            Instruction::Raise { reason, .. } => self.op_raise(reason, module),

            Instruction::MakeFun3 {
                module: mod_idx,
                function: fun_idx,
                arity,
                fun_label,
                num_free,
                dst,
                env,
                index,
                old_uniq,
            } => self.op_make_fun3(
                mod_idx, fun_idx, arity, fun_label, num_free, dst, env, index, old_uniq, module,
            ),

            Instruction::CallFun { arity } => self.op_call_fun(arity, module),

            Instruction::CallFun2 { arity, fun_reg } => self.op_call_fun2(arity, fun_reg, module),

            Instruction::Apply { arity } => self.op_apply(arity, module),

            Instruction::ApplyLast { arity, dealloc } => self.op_apply_last(arity, dealloc, module),

            Instruction::TestArity { fail, src, arity } => {
                self.op_test_arity(fail, src, arity, module)
            }

            Instruction::RecvMarkerReserve { dst } => self.op_recv_marker_reserve(dst, module),

            Instruction::RecvMarkerBind { .. } => self.op_recv_marker_bind(module),

            Instruction::RecvMarkerClear { .. } => self.op_recv_marker_clear(module),

            Instruction::RecvMarkerUse { .. } => self.op_recv_marker_use(module),

            Instruction::BsStartMatch3 { fail, src, dst, .. } => {
                self.op_bs_start_match3(fail, src, dst, module)
            }
            Instruction::BsStartMatch4 { fail, src, dst, .. } => {
                self.op_bs_start_match4(fail, src, dst, module)
            }

            Instruction::BsGetTail { src, dst, .. } => self.op_bs_get_tail(src, dst, module),

            Instruction::BsMatch {
                fail,
                ctx,
                commands,
            } => self.op_bs_match(fail, ctx, commands, module),

            Instruction::BsGetPosition { ctx, dst, .. } => {
                self.op_bs_get_position(ctx, dst, module)
            }

            Instruction::BsSetPosition { ctx, pos } => self.op_bs_set_position(ctx, pos, module),

            Instruction::BsCreateBin {
                fail,
                dst,
                segments,
                ..
            } => self.op_bs_create_bin(fail, dst, segments, module),

            Instruction::BsSkipBits2 {
                fail,
                ms,
                size,
                unit,
            } => self.op_bs_skip_bits2(fail, ms, size, unit, module),

            Instruction::BsTestTail2 { fail, ms, bits } => {
                self.op_bs_test_tail2(fail, ms, bits, module)
            }

            Instruction::BsMatchString {
                fail,
                ms,
                bits,
                string,
            } => self.op_bs_match_string(fail, ms, bits, string, module),

            Instruction::BsGetBinary2 {
                fail,
                ms,
                size,
                size_all,
                unit,
                dst,
                ..
            } => self.op_bs_get_binary2(fail, ms, size, size_all, unit, dst, module),

            Instruction::BsGetInteger2 {
                fail,
                ms,
                size,
                unit,
                flags,
                dst,
                ..
            } => self.op_bs_get_integer2(fail, ms, size, unit, flags, dst, module),

            Instruction::BsGetFloat2 {
                fail,
                ms,
                size,
                unit,
                flags,
                dst,
                ..
            } => self.op_bs_get_float2(fail, ms, size, unit, flags, dst, module),

            Instruction::BsGetUtf8 { fail, ms, dst } => self.op_bs_get_utf8(fail, ms, dst, module),

            Instruction::BsSkipUtf8 { fail, ms } => self.op_bs_skip_utf8(fail, ms, module),

            Instruction::BsSkipUtf16 { fail, ms, flags } => {
                self.op_bs_skip_utf16(fail, ms, flags, module)
            }

            Instruction::BsSkipUtf32 { fail, ms, flags } => {
                self.op_bs_skip_utf32(fail, ms, flags, module)
            }

            Instruction::BsGetUtf16 {
                fail,
                ms,
                flags,
                dst,
            } => self.op_bs_get_utf16(fail, ms, flags, dst, module),

            Instruction::BsGetUtf32 {
                fail,
                ms,
                flags,
                dst,
            } => self.op_bs_get_utf32(fail, ms, flags, dst, module),

            Instruction::BsInitWritable => self.op_bs_init_writable(module),

            Instruction::IsNeExact { fail, a, b } => self.op_is_ne_exact(fail, a, b, module),

            Instruction::IsEq { fail, a, b } => self.op_is_eq(fail, a, b, module),

            Instruction::IsNe { fail, a, b } => self.op_is_ne(fail, a, b, module),

            Instruction::IsFloat { fail, src } => self.op_is_float(fail, src, module),

            Instruction::IsNumber { fail, src } => self.op_is_number(fail, src, module),

            Instruction::IsReference { fail, src } => self.op_is_reference(fail, src, module),

            Instruction::IsPort { fail, src } => self.op_is_port(fail, src, module),

            Instruction::IsBinary { fail, src } => self.op_is_binary(fail, src, module),

            Instruction::IsFunction { fail, src } => self.op_is_function(fail, src, module),

            Instruction::IsFunction2 { fail, src, arity } => {
                self.op_is_function2(fail, src, arity, module)
            }

            Instruction::IsBoolean { fail, src } => self.op_is_boolean(fail, src, module),

            Instruction::IsBitstring { fail, src } => self.op_is_bitstring(fail, src, module),

            Instruction::Badmatch { src } => self.op_badmatch(src, module),

            Instruction::RawRaise => self.op_raw_raise(module),

            Instruction::BuildStacktrace => self.op_build_stacktrace(module),

            Instruction::TryCaseEnd { src } => self.op_try_case_end(src, module),

            Instruction::IfEnd => self.op_if_end(module),
        }
    }

    /// Opcode helper for [`Instruction::Label`] and [`Instruction::Line`].
    ///
    /// Metadata-only markers: advance the IP. Iter 43 will hang the `Line`
    /// debug-info trace on this method without needing to grow the dispatch
    /// table.
    fn op_marker(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// func_info {module, function, arity} -- raise function_clause.
    ///
    /// In the C BEAM, `func_info` is the fall-through target when no
    /// clause of a multi-clause function matches (e.g. `select_val`'s
    /// default label). Reaching it means no clause matched, which in BEAM
    /// is a `function_clause` error.
    ///
    /// OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`.
    /// Semantics: `c_p->freason = EXC_FUNCTION_CLAUSE; goto find_func_info;`
    ///
    /// Opcode helper for [`Instruction::FuncInfo`] (extracted iter 42 Stage 2).
    fn op_func_info(
        &mut self,
        fi_module: &AtomIndex,
        fi_function: &AtomIndex,
        fi_arity: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // The `func_info` opcode is the fall-through target when no
        // clause head matched. OTP's `find_func_info` walks back to
        // the surrounding `func_info` to name the failing function;
        // DREAM has the M:F:A in the opcode operand directly, so
        // attach it as the synthetic top frame on the exception
        // (the IP-based lookup in `build_stacktrace_term` would name
        // the *previous* function whose entry label lies below the
        // FuncInfo of THIS function -- a real off-by-one when the
        // failing function is the immediate successor of another).
        //
        // OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`
        // sets `c_p->current = ip - 3` (the FuncInfo MFA), which is
        // what `build_stacktrace` reads via `erts_lookup_function_info`.
        // The synthetic-top-frame field already exists for `undef`'s
        // missing-MFA shape and serves the same purpose here.
        //
        // Build the args list from x_regs[0..arity] so the top frame
        // reports actual arguments (matching OTP's behaviour for the
        // failing-function frame).
        let mut args_list = Term(Repr::Nil);
        for i in (0..*fi_arity as usize).rev() {
            let arg = self
                .process
                .x_regs
                .get(i)
                .cloned()
                .unwrap_or(Term(Repr::Nil));
            args_list = Term(Repr::Cons(Box::new((arg, args_list))));
        }
        if tracing::enabled!(target: "dreamvm_interp::funcinfo", tracing::Level::TRACE) {
            let stack: String = self
                .process
                .call_stack
                .iter()
                .rev()
                .take(8)
                .map(|f| {
                    format!(
                        "(ret_ip={}, ret_mod={:?})",
                        f.return_ip,
                        f.return_module.as_ref().map(|m| m.name.atom().as_str())
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            tracing::trace!(
                target: "dreamvm_interp::funcinfo",
                pid = self.process.pid.0.id(),
                cur_module = self.cur_module.name.atom().as_str(),
                ip = self.process.ip,
                fi_module = fi_module.atom().as_str(),
                fi_function = fi_function.atom().as_str(),
                fi_arity,
                stack = stack.as_str(),
                "funcinfo",
            );
        }
        let mut exc = dreamvm_error::Exception::function_clause_no_interner();
        exc.synthetic_top_frame = Some(Box::new((
            Term(Repr::Atom(fi_module.clone())),
            Term(Repr::Atom(fi_function.clone())),
            args_list,
        )));
        Err(InterpError::Exception(exc))
    }

    /// move {src, dst}
    /// Opcode helper for [`Instruction::Move`] (extracted iter 42 Stage 2).
    fn op_move(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        store_register(*dst, v, self.process)?;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// return
    /// Opcode helper for [`Instruction::Return`] (extracted iter 42 Stage 2).
    fn op_return(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        match self.process.call_stack.pop() {
            Some(frame) => {
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                    // `apply_fun` barrier: closure body finished.
                    if !self.process.pending_apply_fun.is_empty() {
                        // (#54 chunk 4+5) A HO BIF parked the process with a
                        // continuation. Resume the HO BIF with the closure result.
                        let closure_result = self.process.x_regs[0].clone();
                        return self.handle_sentinel_with_pending_apply_fun(closure_result);
                    }
                    // No pending continuation: old-style apply_fun_inner recursion path.
                    return Ok(DispatchStep::Halt(self.process.x_regs[0].clone()));
                }
                // Per-Return trace (companion to `tail_return`). The tail trace
                // fires from `tail_return_step` (BIF-tail-pop, call_ext_only
                // post-handle); this fires from the regular `Return` opcode
                // (non-tail call unwinding). Together they cover every
                // call_stack pop the dispatcher does, surfacing the
                // cross-module-return chain when iter 43-class diagnostics
                // need it. Enable with: DREAM_LOG=dreamvm_interp::return=trace
                tracing::trace!(
                    target: "dreamvm_interp::return",
                    pid = self.process.pid.0.id(),
                    from = self.cur_module.name.atom().as_str(),
                    from_ip = self.process.ip,
                    to_ip = frame.return_ip,
                    to_mod = frame.return_module.as_ref().map(|m| m.name.atom().as_str()),
                    "return",
                );
                self.process.ip = frame.return_ip;
                // Restore the caller's Y-stack watermark. In OTP, the CP stored on
                // the stack between frames ensures E is always rewound to the caller's
                // frame boundary on Deallocate+return. DREAM separates the CP into
                // `call_stack`, so `Deallocate N` only moves `y_top` by N -- which is
                // wrong when the callee's final frame differs in size from what the
                // tail-call path left (the `call_last K < frame_size` bug). Restoring
                // `caller_y_top` here gives DREAM the same semantic as OTP's CP unwind.
                self.process.y_top = frame.caller_y_top;
                // Cross-module return: switch self.cur_module back to the caller's module.
                if let Some(caller_module) = frame.return_module {
                    self.cur_module = caller_module;
                }

                // Chain B: emit return_to trace event if TRACE_RETURN_TO is set.
                // OTP: `erts_trace_return_to` in erl_trace.c:1038.
                if self.process.trace_flags != 0
                    && let Some(ctx) = self.proc_ctx.as_deref_mut()
                {
                    use dreamvm_bif_erlang::trace::{emit_return_to_event, process_trace_pair};
                    use dreamvm_process::trace_flags::TRACE_RETURN_TO;

                    let cur_pid = self.process.pid.inner().clone();
                    let (tf, tracer) = process_trace_pair(ctx.table, &cur_pid);
                    if tf & TRACE_RETURN_TO != 0
                        && let Some(tracer_pid) = tracer
                    {
                        // Find the MFA at the return IP in the now-active module.
                        let (m, f, a) = self
                            .cur_module
                            .function_at_ip(self.process.ip)
                            .map(|fi| {
                                (
                                    fi.name.atom().as_str().to_string(),
                                    fi.name.atom().as_str().to_string(),
                                    fi.arity,
                                )
                            })
                            .unwrap_or_else(|| {
                                (
                                    self.cur_module.name.atom().as_str().to_string(),
                                    "unknown".to_string(),
                                    0,
                                )
                            });
                        // Name is the module name and func name; get module name separately.
                        let mod_name = self.cur_module.name.atom().as_str().to_string();
                        emit_return_to_event(ctx.table, &cur_pid, &tracer_pid, &mod_name, &f, a);
                        let _ = m;
                    }
                }
            }
            None => return Ok(DispatchStep::Halt(self.process.x_regs[0].clone())),
        };
        Ok(DispatchStep::Continue)
    }

    // ---------------------------------------------------------------------------
    // HO BIF sentinel handler (#54 chunks 4-5)
    // ---------------------------------------------------------------------------

    /// Called when the `APPLY_FUN_RETURN_SENTINEL` is popped with
    /// `!pending_apply_fun.is_empty()`. The closure body finished normally;
    /// `closure_result` is the value in X[0] at pop time.
    ///
    /// Dispatches to the appropriate resume hook based on the continuation
    /// variant, then either:
    /// - Sets `self.process.ip = resume_ip` and returns `Continue` (final
    ///   result placed in X[0], outer execution resumes), or
    /// - Sets up the next iteration (via `setup_closure_entry`) and returns
    ///   `Continue` (next closure entry in `self.process.ip`).
    ///
    /// On exception from the resume hook, returns `Err(InterpError::Exception)`.
    ///
    /// # Continuation stack (#135)
    ///
    /// `pending_apply_fun` is a `Vec<PendingApplyFun>` (LIFO stack). This
    /// function pops the TOP entry (the innermost active HO BIF). If the BIF
    /// produces another `ApplyFunCall`, the new continuation is pushed back on
    /// top; outer continuations waiting below are untouched. This supports
    /// nested HO BIF calls (e.g. `ets:foldl(F1, ..., Outer)` where F1's body
    /// calls `ets:foldl(F2, ..., Inner)`) without clobbering the outer
    /// continuation. The depth cap (`apply_fun_depth <= 256`) bounds growth.
    fn handle_sentinel_with_pending_apply_fun(
        &mut self,
        closure_result: dreamvm_term::Term,
    ) -> Result<DispatchStep, InterpError> {
        use dreamvm_process::PendingApplyFun;

        let pending =
            self.process.pending_apply_fun.pop().expect(
                "handle_sentinel_with_pending_apply_fun: pending_apply_fun stack was empty",
            );

        let resume_ip = pending.resume_ip;

        let bif_result = match pending.continuation {
            ApplyFunContinuation::MapsUpdateWith3 { pairs, key, idx } => {
                resume_maps_update_with_3(pairs, key, idx, closure_result)
                    .map_err(InterpError::Exception)?
            }
            ApplyFunContinuation::MapsUpdateWith4 { pairs, key, idx } => {
                resume_maps_update_with_4(pairs, key, idx, closure_result)
                    .map_err(InterpError::Exception)?
            }
            ApplyFunContinuation::EtsFold {
                objects,
                next_idx,
                acc,
                fun_term,
                kind,
            } => {
                let ctx = self.proc_ctx.as_deref_mut();
                resume_ets_fold(
                    self.process,
                    ctx,
                    objects,
                    next_idx,
                    acc,
                    fun_term,
                    kind,
                    closure_result,
                )
                .map_err(InterpError::Exception)?
            }
        };

        match bif_result {
            BifReturn::Term(result) => {
                // HO BIF is done: place result in X[0] and continue from resume_ip.
                self.process.x_regs[0] = result;
                self.process.ip = resume_ip;
                Ok(DispatchStep::Continue)
            }
            BifReturn::ApplyFunCall { cont } => {
                // Next iteration: closure entry is already set up in self.process.ip
                // (done by setup_closure_entry inside the resume hook).
                let closure_entry_ip = self.process.ip;
                self.process.pending_apply_fun.push(PendingApplyFun {
                    continuation: cont,
                    wait_signal: None,
                    closure_entry_ip,
                    resume_ip,
                });
                // Continue dispatch: the next instruction is the closure entry.
                Ok(DispatchStep::Continue)
            }
            BifReturn::Trap(_) => {
                unreachable!("HO BIF resume hooks do not emit Trap")
            }
        }
    }

    /// call {arity, label}
    /// Opcode helper for [`Instruction::Call`] (extracted iter 42 Stage 2).
    fn op_call(
        &mut self,
        arity: &u32,
        label: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Always save self.cur_module so that cross-module tail calls inside
        // the callee (CallExtOnly) do not corrupt the module context
        // on return. In a purely same-module world `return_module: None`
        // would be safe; in the OTP stdlib gen_server <-> gen mutually
        // recursive tail-call pattern it is not.
        self.process.call_stack.push(ReturnFrame {
            return_ip: self.process.ip + 1,
            return_module: Some(Arc::clone(&self.cur_module)),
            caller_y_top: self.process.y_top,
        });
        self.process.ip = resolve_label(&self.cur_module, *label)?;
        let _ = arity;
        Ok(DispatchStep::Continue)
    }

    /// call_only {arity, label} -- tail call; no return frame pushed.
    /// Opcode helper for [`Instruction::CallOnly`] (extracted iter 42 Stage 2).
    fn op_call_only(
        &mut self,
        arity: &u32,
        label: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip = resolve_label(&self.cur_module, *label)?;
        let _ = arity;
        Ok(DispatchStep::Continue)
    }

    /// Whether `(erlang, func_name, arity)` is one of the process-dictionary
    /// intercepts dispatched directly against the live `Process`'s pdict.
    fn is_pdict_intercept(func_name: &str, arity: u32) -> bool {
        matches!(
            (func_name, arity),
            ("get", 0 | 1) | ("put", 2) | ("erase", 0 | 1) | ("get_keys", 0 | 1)
        )
    }

    /// Dispatch one of the `erlang:{get,put,erase,get_keys}` pdict intercepts
    /// against the live process pdict, writing the result into `x_regs[0]`.
    /// Callers must have already verified `is_pdict_intercept(func_name, arity)`
    /// returns true (the unmatched arm panics).
    ///
    /// The /0 forms have no BIF-table entries (they need process state and
    /// cannot be expressed as stateless BIFs). The /1+ forms have BIF-table
    /// registrations kept for IR-lowering BifRef (`get/1`) and
    /// `erlang:is_builtin/3` BEAM compat (`get/1`, `put/2`); their bodies
    /// are `unreachable!()` because this intercept always fires before
    /// `bif_table.dispatch` / `bif_table.lookup` is reached.
    /// OTP: `bif.c` get_0 / get_1 / put_2 / erase_0 / erase_1 / get_keys_0 /
    /// get_keys_1 in `erts/emulator/beam/bif.c`.
    fn dispatch_pdict_intercept(&mut self, func_name: &str, arity: u32) {
        match (func_name, arity) {
            ("get", 0) => {
                self.process.x_regs[0] = self.process.pdict_to_list();
            }
            ("get", 1) => {
                let key = self.process.x_regs[0].clone();
                self.process.x_regs[0] = self.process.pdict_get(&key);
            }
            ("put", 2) => {
                let key = self.process.x_regs[0].clone();
                let val = self.process.x_regs[1].clone();
                self.process.x_regs[0] = self.process.pdict_put(key, val);
            }
            ("erase", 0) => {
                self.process.x_regs[0] = self.process.pdict_erase_all();
            }
            ("erase", 1) => {
                let key = self.process.x_regs[0].clone();
                self.process.x_regs[0] = self.process.pdict_erase(&key);
            }
            ("get_keys", 0) => {
                self.process.x_regs[0] = self.process.pdict_keys();
            }
            ("get_keys", 1) => {
                let val = self.process.x_regs[0].clone();
                self.process.x_regs[0] = self.process.pdict_keys_for_value(&val);
            }
            _ => unreachable!("dispatch_pdict_intercept: gate is is_pdict_intercept"),
        }
    }

    /// Write `value` to X[0] and finish a single-result intercept. Non-tail
    /// advances IP and returns `Continue`; tail pops the call stack via
    /// `tail_return_step`. Shared by the simple-shape intercepts that boil
    /// down to "BIF returned a Term, charge nothing, advance".
    fn finish_intercept_value(
        &mut self,
        value: Term,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        self.process.x_regs[0] = value;
        if is_tail {
            self.tail_return_step()
        } else {
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        }
    }

    /// Try the `code:*` intercept (D1b). Returns `None` when the module isn't
    /// `code` or `dispatch_code_bif` doesn't recognise the function (falls
    /// through to autoload + undef). `is_tail` selects between non-tail
    /// (ip += 1) and tail (`tail_return_step`).
    fn try_intercept_code(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "code" {
            return None;
        }
        let code_result = self.proc_ctx.as_mut().and_then(|ctx| {
            dispatch_code_bif(self.process, ctx, func_name, arity, self.bif_table)
        })?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(match code_result {
            Ok(v) => self.finish_intercept_value(v, is_tail),
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Try the `init:*` intercept (iter 18). DREAM has no init process so the
    /// OTP request loop cannot run; the dispatcher answers a small subset
    /// (currently `get_argument/1`) here. `None` falls through so an
    /// unmodelled `init:*` autoloads `init.beam` and raises undef -- a louder
    /// signal than a wrong answer.
    fn try_intercept_init(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "init" {
            return None;
        }
        let init_result = self
            .proc_ctx
            .as_mut()
            .and_then(|ctx| dispatch_init(self.process, ctx, func_name, arity))?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(match init_result {
            Ok(v) => self.finish_intercept_value(v, is_tail),
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Try the `net_kernel:*` intercept (#87).
    ///
    /// DREAM has no `net_kernel` gen_server on non-distributed nodes.  Any
    /// call that falls through to `net_kernel.beam` would attempt a
    /// `gen_server:call` to the (unregistered) `net_kernel` atom, block
    /// on a `receive`, and deadlock the scheduler thread.
    ///
    /// Currently intercepts: `longnames/0`, `dflag_unicode_io/1`.  All other
    /// `net_kernel:*` calls return `None` (fall through to autoload + undef)
    /// so missing coverage is loud rather than silent.
    fn try_intercept_net_kernel(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "net_kernel" {
            return None;
        }
        let init_args = self.proc_ctx.as_ref().and_then(|ctx| ctx.init_args);
        let result = dispatch_net_kernel(func_name, arity, init_args)?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(self.finish_intercept_value(result, is_tail))
    }

    /// Try the `erl_prim_loader:*` intercept (iter 34). The OTP module sends
    /// requests to the named `erl_prim_loader` process spawned during
    /// emulator startup; DREAM doesn't run that process, so calls would
    /// hang. The intercept resolves the small subset code_server's init
    /// sequence touches against DREAM's own code_path + file primitives.
    fn try_intercept_erl_prim_loader(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erl_prim_loader" {
            return None;
        }
        let args: Vec<Term> = (0..arity as usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();
        let epl_result = self.proc_ctx.as_mut().and_then(|ctx| {
            dispatch_erl_prim_loader(&args, ctx, self.bif_table, func_name, arity)
        })?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(self.finish_intercept_value(epl_result, is_tail))
    }

    /// Intercept `file:*` external calls, bypassing `gen_server:call(file_server_2, ...)`.
    ///
    /// v0.6 Chain F: the `file.erl` module routes most operations through the
    /// `file_server_2` registered gen_server process. DREAM's `file_server_2`
    /// as a proper running gen_server requires Chain A (full OTP AC boot) to
    /// have landed first. This intercept provides the common `file:*` API
    /// surface by delegating directly to the registered `prim_file:*` BIFs,
    /// bypassing the gen_server protocol.
    ///
    /// Unrecognised `file:*` MFAs fall through (`None`), which causes the
    /// dispatch loop to autoload `file.beam` and attempt the gen_server path
    /// -- raising loudly if `file_server_2` is not registered.
    ///
    /// See `dispatch_file_bif` for the full list of handled MFAs and the
    /// `file_server_2` dependency note.
    fn try_intercept_file(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "file" {
            return None;
        }
        let bif_table = self.bif_table;
        let args: Vec<Term> = (0..arity as usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();

        // Async file BIFs (pread/pwrite) return `BifReturn::Trap` and cannot
        // go through the sync-only `dispatch_file_bif` → `finish_intercept_value`
        // path.  We intercept them here and handle Trap correctly.
        //
        // `file:pwrite/2` -- delegates to `prim_file:pwrite/2`.
        // `file:pwrite/3` -- delegates to `prim_file:pwrite/3`.
        // `file:pread/3`  -- delegates to `prim_file:pread/3`.
        // `file:pread/2`  -- delegates to `prim_file:pread/2`.
        //
        // All four are async because positioned I/O can block; we route them
        // through the BIF table so the scheduler's trap/resume machinery
        // handles them correctly.
        let async_prim_name = match (func_name, arity) {
            ("pwrite", 2) | ("pwrite", 3) => Some("pwrite"),
            ("pread", 2) | ("pread", 3) => Some("pread"),
            _ => None,
        };
        if let Some(prim_fn) = async_prim_name {
            // Delegate to `prim_file:fn/arity` via the BIF table.
            // The fd arg (args[0]) is already a `{file_descriptor, prim_file, Resource}`
            // from `file:open/2`; prim_file BIFs accept this shape directly.
            let bif_ref = bif_table.lookup("prim_file", prim_fn, arity)?;
            trace_dispatch(
                if is_tail { "CallExtOnly" } else { "CallExt" },
                module_name,
                func_name,
                dest_arity,
                DispatchOutcome::Intercept,
            );
            return Some(match bif_table.dispatch(bif_ref, &args) {
                Ok(BifReturn::Term(v)) => self.finish_intercept_value(v, is_tail),
                Ok(BifReturn::Trap(future)) => {
                    let resume_ip = if is_tail {
                        // Tail call: pop the caller's frame; resume there.
                        match self.process.call_stack.pop() {
                            Some(frame) => {
                                self.process.y_top = frame.caller_y_top;
                                if let Some(cm) = frame.return_module {
                                    self.cur_module = cm;
                                }
                                frame.return_ip
                            }
                            None => {
                                return Some(Err(InterpError::UnsupportedInstruction {
                                    opcode: 0,
                                    name: "file_async_bif_trap_from_top_level_tail",
                                }));
                            }
                        }
                    } else {
                        self.process.ip + 1
                    };
                    Err(InterpError::Trapped {
                        resume_ip,
                        future: DebugFuture(future),
                    })
                }
                Ok(BifReturn::ApplyFunCall { .. }) => {
                    unreachable!("file:pread/pwrite BIFs are not HO BIFs")
                }
                Err(exc) => Err(InterpError::Exception(exc)),
            });
        }

        // -------------------------------------------------------------------
        // file:consult/1 -- native implementation via prim_file + erly_erl_term.
        //
        // `file.erl:consult/1` opens the file and pipes it through `io:read/3`
        // which requires a running `file_server_2` / I/O server. DREAM's
        // `file_server_2` is a Chain-A item; until it lands, this intercept
        // implements the equivalent using prim_file:read_file/1 (native BIF)
        // and `erly_erl_term::parse_terms` (Rust Erlang-text parser).
        //
        // OTP shape:
        //   file:consult(Filename) -> {ok, [Term]} | {error, enoent} | {error, Reason}
        //
        // OTP source: lib/kernel/src/file.erl:2272-2283.
        // -------------------------------------------------------------------
        if func_name == "consult" && arity == 1 {
            // proc_ctx carries the atom_table; if None (no scheduler context),
            // fall through to the generic dispatch which will raise noproc --
            // the same outcome as before this intercept was added.
            let ctx = self.proc_ctx.as_ref()?;
            let file_result = dispatch_file_consult(&args[0], bif_table, ctx.atom_table);
            trace_dispatch(
                if is_tail { "CallExtOnly" } else { "CallExt" },
                module_name,
                func_name,
                dest_arity,
                DispatchOutcome::Intercept,
            );
            return Some(match file_result {
                Ok(v) => self.finish_intercept_value(v, is_tail),
                Err(exc) => Err(InterpError::Exception(exc)),
            });
        }

        let file_result = dispatch_file_bif(&args, bif_table, func_name, arity)?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(match file_result {
            Ok(v) => self.finish_intercept_value(v, is_tail),
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Intercept `standard_error:start_link/0` -- return `ignore` so
    /// `kernel_sup` removes the temporary child cleanly instead of letting
    /// the supervisor_bridge crash cascade.
    ///
    /// ## Why `ignore` here, not in `standard_error.erl`
    ///
    /// OTP's `standard_error:init/1` does `case (catch start()) of ...` where
    /// `start/0` returns a pid immediately (it just `spawn`s the server loop).
    /// So the `catch` always sees a pid -- `init/1` returns `{ok, Pid, Pid}`
    /// unconditionally.  The server loop then calls `prim_tty:load/0`, which
    /// calls `erlang:load_nif/2`.  DREAM has no NIF runtime, so `load_nif/2`
    /// raises `error:undefined`.  The spawned server crashes; the EXIT signal
    /// reaches the supervisor_bridge (linked to the server); the bridge logs
    /// `gen_server:terminate` and crashes; `kernel_sup` logs
    /// `child_terminated`.  The log flood blindfolds substrate work.
    ///
    /// OTP's `kernel.erl` has NO gate for `standard_error` on `-nouser`
    /// or `-noshell` -- it always starts the child.  That works in OTP
    /// because the `prim_tty` NIF actually loads.  In DREAM's headless
    /// mode, the child cannot boot, and returning `ignore` from
    /// `start_link/0` is the correct BEAM signal: `supervisor_bridge`
    /// converts `ignore` to a normal shutdown, and `kernel_sup`'s
    /// `temporary` restart strategy removes the child without error.
    ///
    /// DREAM already routes all I/O through its own native Rust stderr
    /// surface (`dreamvm-bif-erlang::io_format`), so `standard_error`
    /// being absent does not break anything in the boot path.
    ///
    /// OTP reference: `lib/kernel/src/standard_error.erl` `start_link/0`
    /// and `init/1`; `lib/stdlib/src/supervisor_bridge.erl` `init/1`
    /// (the `ignore` -> normal-shutdown arm); `lib/kernel/src/kernel.erl`
    /// child spec (`restart => temporary`).
    ///
    /// ## Remove when
    ///
    /// Either (a) DREAM ships a native `prim_tty` NIF or equivalent TTY
    /// surface so `standard_error:server/0` can boot, OR (b) OTP gates the
    /// `standard_error` child spec on `-nouser` / `-noshell` in
    /// `kernel.erl` so the cascade never starts in headless mode (file
    /// an OTP issue if this remains a real-world pain point).
    /// Intercept `application_controller:get_env/2,3` -- return `undefined`
    /// (for /2) or `Default` (for /3) when `ac_tab` does not exist.
    ///
    /// OTP's `application_controller:get_env/2,3` calls
    /// `ets:lookup_element(ac_tab, {env, App, Key}, 2, NotFound)`.
    /// When `ac_tab` has not been created (no AC boot, e.g. probes that call
    /// CT modules directly), `ets:lookup_element` raises `{error, badarg}`.
    ///
    /// This intercept returns the OTP-canonical "not found" values without
    /// touching ETS, matching the semantics when the application is not loaded
    /// or started. When `ac_tab` IS registered, `None` falls through to
    /// `application_controller.beam` which uses the real ETS table.
    ///
    /// OTP source: `lib/kernel/src/application_controller.erl:353-366`.
    fn try_intercept_application_controller(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "application_controller" {
            return None;
        }
        // Only intercept when ac_tab is NOT registered. When it is registered,
        // fall through to application_controller.beam for the real ETS lookup.
        let ac_tab_absent = self
            .proc_ctx
            .as_ref()
            .map(|ctx| {
                ctx.ets_registry
                    .as_ref()
                    .is_none_or(|ets| ets.get_by_name("ac_tab").is_none())
            })
            .unwrap_or(true);
        if !ac_tab_absent {
            return None;
        }
        let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
        let result = match (func_name, arity) {
            // application_controller:get_env(App, Key) -> undefined | {ok, Val}
            // Returns `undefined` when ac_tab is absent (app not loaded/started).
            ("get_env", 2) => atom("undefined"),
            // application_controller:get_env(App, Key, Default) -> Default | Val
            // Returns `Default` when ac_tab is absent.
            ("get_env", 3) => self.process.x_regs[2].clone(),
            _ => return None,
        };
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(self.finish_intercept_value(result, is_tail))
    }

    fn try_intercept_standard_error(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "standard_error" || func_name != "start_link" || arity != 0 {
            return None;
        }
        let ignore = Term::atom(erly_symbols::Atom::from_utf8(b"ignore").expect("atom"));
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(self.finish_intercept_value(ignore, is_tail))
    }

    /// Try the runtime `erlang:*` / `erts_internal:*` intercept (v0.5 Phase 2
    /// batch 2+5). Covers boot-path BIFs that need scheduler state the pure
    /// `#[bif]` surface cannot reach. `None` falls through to the pure
    /// `BifTable` so the bread-and-butter `erlang:*` BIFs registered via
    /// `#[bif]` continue to dispatch the same way.
    fn try_intercept_runtime_bif(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" && module_name != "erts_internal" {
            return None;
        }
        let args: Vec<Term> = (0..arity as usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();
        let caller_pid = self.process.pid.inner().clone();
        let rt_result = self.proc_ctx.as_mut().and_then(|ctx| {
            dispatch_runtime_bif(
                module_name,
                func_name,
                arity,
                &args,
                ctx,
                self.bif_table,
                &caller_pid,
            )
        })?;
        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );
        Some(match rt_result {
            Ok(v) => self.finish_intercept_value(v, is_tail),
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Try the `erlang:open_port/2`, `port_command/2,3`, `port_close/1`,
    /// `port_connect/2`, `port_info/1,2` intercept, and the corresponding
    /// `erts_internal:*` forms that back them.
    ///
    /// Returns `None` for non-port MFAs (fast path: only fires when
    /// `module_name` is `"erlang"` or `"erts_internal"` and `func_name` is a
    /// port BIF). Returns `Some(Ok(step))` when handled; `Some(Err(_))` on
    /// failure.
    ///
    /// ## Two-module surface
    ///
    /// OTP's `erlang.erl` port wrappers (`erlang:open_port/2`,
    /// `erlang:port_command/2,3`, etc.) call the corresponding
    /// `erts_internal:*` NIFs which carry the same names and semantics.
    /// DREAM routes *both* module names through the same `dreamvm_port::ops`
    /// implementations so that:
    ///
    /// - `erlang.beam` calling `erts_internal:open_port/2` works.
    /// - Any future call to `erlang:open_port/2` directly still works.
    ///
    /// `erts_internal:port_control/3` and `erts_internal:port_call/3` are
    /// *not* handled here -- DREAM has no loadable port driver substrate and
    /// their `#[bif]` stubs in `dreamvm-bif-erlang` return `badarg` as an
    /// honest-error.
    ///
    /// Requires `ctx.port_table` to be `Some`; returns `None` otherwise
    /// (falls through to the BIF table stub which returns badarg, which is the
    /// correct pre-v0.6 behaviour for schedulers that do not wire a port table).
    ///
    /// `port_command` may return `BifReturn::Trap`; in that case this method
    /// surfaces it as `InterpError::Trapped` with `resume_ip = ip + 1` (or
    /// tail-return-equivalent).
    ///
    /// OTP: `erlang.erl` line 7986 (`open_port`), 11949/12008 (`port_command`),
    /// 12065 (`port_connect`), 12109 (`port_close`), 12261/12315 (`port_info`);
    /// `erts/preloaded/src/erts_internal.erl` lines 183-277 (NIF stubs).
    fn try_intercept_port(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        // Accept both "erlang" (direct BIF) and "erts_internal" (wrapper target).
        if module_name != "erlang" && module_name != "erts_internal" {
            return None;
        }
        let is_port_bif = matches!(
            (func_name, arity),
            ("ports", 0)
                | ("open_port", 2)
                | ("port_command", 2)
                | ("port_command", 3)
                | ("port_close", 1)
                | ("port_connect", 2)
                | ("port_info", 1)
                | ("port_info", 2)
        );
        if !is_port_bif {
            return None;
        }
        let ctx = self.proc_ctx.as_mut()?;
        let port_table = ctx.port_table.as_mut()?;

        let args: Vec<Term> = (0..arity as usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();

        // Retrieve the tokio handle from the current scheduler context.
        // The scheduler runs inside a tokio runtime, so Handle::current() is
        // always valid here.
        let handle = tokio::runtime::Handle::current();

        let result: Result<dreamvm_error::BifReturn, dreamvm_error::Exception> =
            match (func_name, arity) {
                // erlang:ports/0 -- return a list of all currently-open Port terms.
                //
                // Only on the "erlang" surface; erts_internal does not export ports/0.
                //
                // OTP source: `erts/emulator/beam/bif.c::ports_0` --
                //   `erts_ptab_list(BIF_P, &erts_port)`.
                // The list is unordered (OTP does not guarantee ordering for this BIF).
                ("ports", 0) if module_name == "erlang" => {
                    let port_terms: Vec<Term> = port_table
                        .port_erl_ids()
                        .map(|erl_port| Term(Repr::Port(DreamPort::new(erl_port))))
                        .collect();
                    let mut list = Term(Repr::Nil);
                    for pt in port_terms.into_iter().rev() {
                        list = Term(Repr::Cons(Box::new((pt, list))));
                    }
                    Ok(dreamvm_error::BifReturn::Term(list))
                }
                // open_port/2 -- both erlang: and erts_internal: forms.
                //
                // OTP: `erlang.erl:7986` -> `erts_internal:open_port/2` (NIF).
                // `erts_internal.erl:183`.
                ("open_port", 2) => {
                    let owner_pid = self.process.pid.inner().clone();
                    dreamvm_port::ops::open_port(
                        args[0].clone(),
                        args[1].clone(),
                        owner_pid,
                        port_table,
                        &handle,
                    )
                    .map(dreamvm_error::BifReturn::Term)
                }
                // port_command/2 -- erlang: direct form (arity 2 with implicit []).
                //
                // OTP: `erlang.erl:11949` -> `erts_internal:port_command(Port, Data, [])`.
                ("port_command", 2) => {
                    dreamvm_port::ops::port_command(args[0].clone(), args[1].clone(), port_table)
                }
                // port_command/3 -- erts_internal: form with explicit Flags list.
                //
                // OTP: `erts_internal.erl:186` (NIF stub); flags are `force` and
                // `nosuspend`. DREAM ignores the flags (the underlying `port_command`
                // does a synchronous or trapped write; `nosuspend` semantics require
                // back-pressure plumbing that DREAM does not have). The flags arg is
                // accepted and silently ignored, matching the "best-effort" contract
                // that `nosuspend` implies.
                //
                // OTP source: `erts/preloaded/src/erts_internal.erl:186`;
                // `erts/preloaded/src/erlang.erl:12008`.
                ("port_command", 3) => {
                    // args[2] is the flags list; validate it is a list but ignore content.
                    let flags = &args[2];
                    let _flags_valid = {
                        let mut cur = flags.clone();
                        let mut ok = true;
                        loop {
                            match cur.into_repr() {
                                dreamvm_term::Repr::Nil => break,
                                dreamvm_term::Repr::Cons(cell) => {
                                    let (_head, tail) = *cell;
                                    cur = tail;
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        ok
                    };
                    if !_flags_valid {
                        Err(dreamvm_error::Exception::badarg_no_interner())
                    } else {
                        dreamvm_port::ops::port_command(
                            args[0].clone(),
                            args[1].clone(),
                            port_table,
                        )
                    }
                }
                // port_close/1 -- both erlang: and erts_internal: forms.
                //
                // OTP: `erlang.erl:12109` -> `erts_internal:port_close/1` (NIF).
                // `erts_internal.erl:202`.
                ("port_close", 1) => {
                    match dreamvm_port::ops::port_close(args[0].clone(), port_table, &handle) {
                        Ok((result_term, closed_info)) => {
                            // Deliver {Port, closed} to the owner mailbox if the
                            // port was open. OTP delivers this synchronously.
                            if let Some((port_id, owner_pid)) = closed_info {
                                let closed_msg = dreamvm_port::ops::port_closed_message(&port_id);
                                ctx.table.send(&owner_pid, closed_msg);
                                // Wake the owner if it was waiting on a message.
                                ctx.wakeups.push(owner_pid);
                            }
                            Ok(dreamvm_error::BifReturn::Term(result_term))
                        }
                        Err(exc) => Err(exc),
                    }
                }
                // port_connect/2 -- both erlang: and erts_internal: forms.
                //
                // OTP: `erlang.erl:12065` -> `erts_internal:port_connect/2` (NIF).
                // `erts_internal.erl:195`.
                ("port_connect", 2) => {
                    match dreamvm_port::ops::port_connect(
                        args[0].clone(),
                        args[1].clone(),
                        port_table,
                    ) {
                        Ok((result_term, _connect_info)) => {
                            // _connect_info is (erl_port, old_owner, new_owner) used to
                            // deliver {Port, connected} to old_owner. OTP delivers this
                            // message to the old owner; v0.6-IN to deliver here.
                            // For now: return true and leave message delivery as a gap.
                            Ok(dreamvm_error::BifReturn::Term(result_term))
                        }
                        Err(exc) => Err(exc),
                    }
                }
                // port_info/1 -- both erlang: and erts_internal: forms.
                //
                // OTP: `erlang.erl:12261` -> `erts_internal:port_info/1` (NIF).
                // `erts_internal.erl:234`.
                ("port_info", 1) => dreamvm_port::ops::port_info_1(args[0].clone(), port_table)
                    .map(dreamvm_error::BifReturn::Term),
                // port_info/2 -- both erlang: and erts_internal: forms.
                //
                // OTP: `erlang.erl:12315` -> `erts_internal:port_info/2` (NIF).
                // `erts_internal.erl:271`.
                ("port_info", 2) => {
                    dreamvm_port::ops::port_info_2(args[0].clone(), args[1].clone(), port_table)
                        .map(dreamvm_error::BifReturn::Term)
                }
                _ => return None,
            };

        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );

        Some(match result {
            Ok(dreamvm_error::BifReturn::Term(v)) => self.finish_intercept_value(v, is_tail),
            Ok(dreamvm_error::BifReturn::Trap(future)) => {
                // port_command traps on async write; park the process.
                let resume_ip = if is_tail {
                    // Tail call: there's no return frame to pop; when the
                    // future completes the process returns to its caller.
                    // Use the tail-return sentinel so the scheduler knows to
                    // call tail_return_step on resume.
                    APPLY_FUN_RETURN_SENTINEL
                } else {
                    self.process.ip + 1
                };
                Err(InterpError::Trapped {
                    resume_ip,
                    future: DebugFuture(future),
                })
            }
            Ok(dreamvm_error::BifReturn::ApplyFunCall { .. }) => {
                unreachable!("port BIFs are not HO BIFs -- ApplyFunCall is impossible here")
            }
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Try the `persistent_term:*` intercept (Chain S Phase 1).
    ///
    /// Routes all `persistent_term:*` calls through the per-VM PersistentTermTable.
    fn try_intercept_persistent_term(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "persistent_term" {
            return None;
        }
        let table = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.persistent_term_table.clone())?;

        let args: Vec<Term> = (0..arity as usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();

        let result = dreamvm_persistent_term::dispatch::dispatch(
            module_name,
            func_name,
            arity,
            &args,
            &table,
        )?;

        trace_dispatch(
            if is_tail { "CallExtOnly" } else { "CallExt" },
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Intercept,
        );

        Some(match result {
            Ok(dreamvm_error::BifReturn::Term(v)) => self.finish_intercept_value(v, is_tail),
            Ok(dreamvm_error::BifReturn::Trap(_)) => {
                unreachable!("persistent_term BIFs do not trap")
            }
            Ok(dreamvm_error::BifReturn::ApplyFunCall { .. }) => {
                unreachable!("persistent_term BIFs are not HO BIFs")
            }
            Err(exc) => Err(InterpError::Exception(exc)),
        })
    }

    /// Try the `erlang:apply/3` intercept. Returns `None` for non-apply MFAs;
    /// `Some(Ok(step))` when handled (caller returns the step); `Some(Err(_))`
    /// on badarg / undef / BIF failure.
    ///
    /// Shared by `op_call_ext` (`is_tail=false`) and `op_call_ext_only`
    /// (`is_tail=true`). The two paths differ in:
    /// - The trace label (`CallExtApply3` vs `CallExtOnlyApply3`).
    /// - BIF success: non-tail does `ip += 1` and falls through to
    ///   `DispatchStep::Continue`; tail pops the call stack via
    ///   `tail_return_step` (with explicit `APPLY_FUN_RETURN_SENTINEL` +
    ///   trap handling so a trap from a top-level tail BIF is rejected
    ///   rather than corrupting the dispatch state).
    /// - UserCall: non-tail pushes a return frame before swapping
    ///   `cur_module`/`ip`; tail swaps directly.
    /// - ProcessBif success: non-tail `ip += 1`; tail `tail_return_step`.
    ///
    /// OTP: `erlang:apply/3` is not a regular BIF -- the emulator special-
    /// cases it in `beam_emu.c` `call_ext*` to expand the arg list into
    /// registers and jump directly to the target. DREAM mirrors this via
    /// `module_table` cross-module dispatch.
    fn try_intercept_apply3(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || func_name != "apply" || arity != 3 {
            return None;
        }
        let trace_label = if is_tail {
            "CallExtOnlyApply3"
        } else {
            "CallExtApply3"
        };
        // x0 = Module (atom), x1 = Function (atom), x2 = Args (list).
        let apply_m = self.process.x_regs[0].clone();
        let apply_f = self.process.x_regs[1].clone();
        let apply_a = self.process.x_regs[2].clone();
        let m_idx = match &apply_m.0 {
            Repr::Atom(idx) => idx.clone(),
            _ => return Some(Err(InterpError::Exception(Exception::badarg_no_interner()))),
        };
        let f_idx = match &apply_f.0 {
            Repr::Atom(idx) => idx.clone(),
            _ => return Some(Err(InterpError::Exception(Exception::badarg_no_interner()))),
        };
        // Expand args list (BEFORE the destructive x_regs splat -- a
        // post-autoload re-entry reads M/F/Args still in x_regs[0..2]).
        let mut expanded: Vec<Term> = Vec::new();
        {
            let mut cur_arg = &apply_a;
            loop {
                match &cur_arg.0 {
                    Repr::Nil => break,
                    Repr::Cons(pair) => {
                        expanded.push(pair.0.clone());
                        cur_arg = &pair.1;
                    }
                    _ => {
                        return Some(Err(InterpError::Exception(Exception::badarg_no_interner())));
                    }
                }
            }
        }
        let eff_arity = expanded.len() as u32;
        let target_mod_name = m_idx.atom().as_str().to_owned();
        let target_fun_name = f_idx.atom().as_str().to_owned();
        // Module-level intercepts: check before BIF lookup and autoload so
        // we short-circuit without loading the target module's beam.
        // `standard_error:start_link/0` -> `ignore` (see
        // `try_intercept_standard_error` for the full rationale).
        if let Some(result) = self.try_intercept_standard_error(
            &target_mod_name,
            &target_fun_name,
            eff_arity,
            eff_arity,
            is_tail,
        ) {
            return Some(result);
        }
        // D1b auto-load hook: signal the scheduler to resolve M.beam and
        // re-run this opcode when the MFA is neither a native BIF nor a
        // loaded user module. Must run BEFORE the destructive x_regs splat
        // since `resume_ip = self.process.ip` re-enters this intercept and
        // reads M/F/Args from x_regs[0..2].
        let static_bif_ref = self
            .bif_table
            .lookup(&target_mod_name, &target_fun_name, eff_arity);
        let process_bif_ref = if static_bif_ref.is_none() {
            self.proc_ctx.as_ref().and_then(|ctx| {
                ctx.process_bif_table
                    .lookup(&target_mod_name, &target_fun_name, eff_arity)
            })
        } else {
            None
        };
        // Two-source module-presence: proc_ctx.module_table is the live
        // cross-module dispatch table; process.module_table is the
        // proc_ctx-less fallback (Vm::call / fun-body dispatch).
        let target_module_present = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.module_table.as_ref())
            .map(|mt| mt.contains_key(&m_idx))
            .unwrap_or(false)
            || self
                .process
                .module_table
                .as_ref()
                .map(|mt| mt.contains_key(&m_idx))
                .unwrap_or(false);
        // Check ETS BIF table for `ets:*` calls routed via erlang:apply/3.
        // The ETS intercept lives in `op_call_ext`, not in the BIF table, so
        // it is not found by `static_bif_ref`. Without this check, `apply(ets,
        // insert, [...])` falls through to autoload (fails: no `ets.beam` on
        // disk) and returns `undef`. Checked BEFORE the autoload signal.
        let ets_bif_ref = if static_bif_ref.is_none() && process_bif_ref.is_none() {
            self.proc_ctx.as_ref().and_then(|ctx| {
                ctx.ets_bif_table
                    .and_then(|t| t.lookup(&target_fun_name, eff_arity))
                    .map(|idx| (idx, false))
                    .or_else(|| {
                        ctx.ets_ho_bif_table
                            .and_then(|t| t.lookup(&target_fun_name, eff_arity))
                            .map(|idx| (idx, true))
                    })
            })
        } else {
            None
        };
        if static_bif_ref.is_none()
            && process_bif_ref.is_none()
            && ets_bif_ref.is_none()
            && !target_module_present
        {
            let can_autoload = self
                .proc_ctx
                .as_ref()
                .map(|ctx| ctx.code_server.is_some())
                .unwrap_or(false);
            return Some(self.signal_autoload(
                trace_label,
                m_idx.clone(),
                f_idx.clone(),
                eff_arity,
                apply_a.clone(),
                can_autoload,
            ));
        }
        // Safe to splat args into x_regs now -- BIF dispatch uses
        // `expanded_args` directly but the splat keeps the register shape
        // consistent for post-BIF observers (trap/resume, traces).
        let expanded_args = expanded.clone();
        for (i, arg) in expanded.into_iter().enumerate() {
            if i >= self.process.x_regs.len() {
                self.process.x_regs.resize(i + 1, Term(Repr::Nil));
            }
            self.process.x_regs[i] = arg;
        }
        // BEAM-faithful precedence (Phase 0 task #71): native BIF wins
        // over the auto-loaded `.beam` body for `apply(M, F, Args)`.
        if let Some(bif_ref) = static_bif_ref {
            trace_dispatch(
                trace_label,
                &target_mod_name,
                &target_fun_name,
                eff_arity,
                DispatchOutcome::Bif,
            );
            match self.bif_table.dispatch(bif_ref, &expanded_args) {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    if !is_tail {
                        self.process.ip += 1;
                        return Some(Ok(DispatchStep::Continue));
                    }
                    // Tail path: pop the frame manually (need to reject a
                    // top-level-tail-BIF return, which `tail_return_step`
                    // can't express).
                    match self.process.call_stack.pop() {
                        Some(frame) => {
                            if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                                if !self.process.pending_apply_fun.is_empty() {
                                    let closure_result = self.process.x_regs[0].clone();
                                    return Some(
                                        self.handle_sentinel_with_pending_apply_fun(closure_result),
                                    );
                                }
                                return Some(Ok(DispatchStep::Halt(
                                    self.process.x_regs[0].clone(),
                                )));
                            }
                            self.process.y_top = frame.caller_y_top;
                            self.process.ip = frame.return_ip;
                            if let Some(cm) = frame.return_module {
                                self.cur_module = cm;
                            }
                            Some(Ok(DispatchStep::Continue))
                        }
                        None => Some(Ok(DispatchStep::Halt(self.process.x_regs[0].clone()))),
                    }
                }
                Ok(BifReturn::Trap(future)) => {
                    // BIF returned a future: non-tail = ip+1; tail = pop frame.
                    if !is_tail {
                        self.process.ip += 1;
                        return Some(Err(InterpError::Trapped {
                            resume_ip: self.process.ip,
                            future: DebugFuture(future),
                        }));
                    }
                    match self.process.call_stack.pop() {
                        Some(frame) if frame.return_ip == APPLY_FUN_RETURN_SENTINEL => {
                            Some(Err(InterpError::UnsupportedInstruction {
                                opcode: 0,
                                name: "trap_from_top_level_tail_call",
                            }))
                        }
                        Some(frame) => {
                            self.process.y_top = frame.caller_y_top;
                            self.process.ip = frame.return_ip;
                            if let Some(cm) = frame.return_module {
                                self.cur_module = cm;
                            }
                            Some(Err(InterpError::Trapped {
                                resume_ip: self.process.ip,
                                future: DebugFuture(future),
                            }))
                        }
                        None => Some(Err(InterpError::UnsupportedInstruction {
                            opcode: 0,
                            name: "trap_from_top_level_tail_call",
                        })),
                    }
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    // HO BIF returned a continuation: non-tail = ip+1; tail mirrors
                    // the Trap arm (no current HO BIF is tail-called, but be safe).
                    if !is_tail {
                        self.process.ip += 1;
                        return Some(Err(InterpError::ApplyFunRequested {
                            closure_entry_ip: self.process.ip,
                            resume_ip: self.process.ip,
                            cont: Box::new(cont),
                        }));
                    }
                    Some(Err(InterpError::UnsupportedInstruction {
                        opcode: 0,
                        name: "apply_fun_call_from_tail_bif",
                    }))
                }
                Err(exc) => Some(Err(InterpError::Exception(exc))),
            }
        } else if let Some(idx) = process_bif_ref {
            trace_dispatch(
                trace_label,
                &target_mod_name,
                &target_fun_name,
                eff_arity,
                DispatchOutcome::ProcessBif,
            );
            let ctx = self.proc_ctx.as_mut().expect("checked above");
            match ctx
                .process_bif_table
                .dispatch(idx, &self.process.pid, &expanded_args, ctx.table)
            {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
                    if is_tail {
                        Some(self.tail_return_step())
                    } else {
                        self.process.ip += 1;
                        Some(Ok(DispatchStep::Continue))
                    }
                }
                Ok(BifReturn::Trap(future)) => {
                    // Process BIFs don't currently trap; route anyway for
                    // consistency with the BifReturn shape.
                    if is_tail {
                        Some(Err(InterpError::UnsupportedInstruction {
                            opcode: 0,
                            name: "trap_from_process_bif_tail",
                        }))
                    } else {
                        self.process.ip += 1;
                        Some(Err(InterpError::Trapped {
                            resume_ip: self.process.ip,
                            future: DebugFuture(future),
                        }))
                    }
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    // Process BIFs don't currently emit ApplyFunCall; wire the arm.
                    if is_tail {
                        Some(Err(InterpError::UnsupportedInstruction {
                            opcode: 0,
                            name: "apply_fun_call_from_process_bif_tail",
                        }))
                    } else {
                        self.process.ip += 1;
                        Some(Err(InterpError::ApplyFunRequested {
                            closure_entry_ip: self.process.ip,
                            resume_ip: self.process.ip,
                            cont: Box::new(cont),
                        }))
                    }
                }
                Err(exc) => Some(Err(InterpError::Exception(exc))),
            }
        } else if let Some((ets_idx, _is_ho)) = ets_bif_ref {
            // ETS BIF table dispatch: `apply(ets, Func, Args)` route.
            // Parallel to the `op_call_ext` ETS branch; only the non-HO path
            // for now (the HO ETS BIFs like `foldl` are rare in preamble code).
            trace_dispatch(
                trace_label,
                &target_mod_name,
                &target_fun_name,
                eff_arity,
                DispatchOutcome::Bif,
            );
            let ctx = self.proc_ctx.as_mut().expect("checked above");
            let ets = ctx.ets_registry.as_mut();
            let caller_erl = self.process.pid.inner().clone();
            match ets {
                Some(ets) => match ctx
                    .ets_bif_table
                    .expect("ets_bif_ref found above")
                    .dispatch(ets_idx, &caller_erl, &expanded_args, ets)
                {
                    Ok(result) => {
                        self.process.x_regs[0] = result;
                        if is_tail {
                            Some(self.tail_return_step())
                        } else {
                            self.process.ip += 1;
                            Some(Ok(DispatchStep::Continue))
                        }
                    }
                    Err(exc) => Some(Err(InterpError::Exception(exc))),
                },
                None => Some(Err(InterpError::Exception(Exception::badarg_no_interner()))),
            }
        } else {
            // Not a native BIF: dispatch into the user module. The
            // autoload check above guarantees the target is in SOME
            // module_table (else the autoload signal already returned).
            // A `!dispatched` outcome means the module is loaded but the
            // export is missing -- OTP raises `error:undef`.
            let target_mod: Option<Arc<DreamModule>> = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.module_table.as_ref())
                .and_then(|mt| mt.get(&m_idx).cloned())
                .or_else(|| {
                    self.process
                        .module_table
                        .as_ref()
                        .and_then(|mt| mt.get(&m_idx).cloned())
                });
            let dispatched = if let Some(target_mod) = target_mod {
                if let Some(entry_ip) = find_function_entry_ip(&target_mod, &f_idx, eff_arity) {
                    trace_dispatch(
                        trace_label,
                        &target_mod_name,
                        &target_fun_name,
                        eff_arity,
                        DispatchOutcome::UserModule,
                    );
                    if !is_tail {
                        self.process.call_stack.push(ReturnFrame {
                            return_ip: self.process.ip + 1,
                            return_module: Some(Arc::clone(&self.cur_module)),
                            caller_y_top: self.process.y_top,
                        });
                    }
                    self.cur_module = target_mod;
                    self.process.ip = entry_ip;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !dispatched {
                // Synthesise the missing-MFA top frame so callers
                // pattern-matching on undef stacktraces (call_h,
                // gen_server terminate) can detect the unexported
                // callback. apply_a is the original args list.
                return Some(Err(InterpError::Exception(
                    Exception::undef_with_mfa_no_interner(
                        apply_m.clone(),
                        apply_f.clone(),
                        apply_a.clone(),
                    ),
                )));
            }
            Some(Ok(DispatchStep::Continue))
        }
    }

    /// Try the `erlang:apply/2` intercept. Returns `None` for non-apply MFAs;
    /// `Some(Ok(step))` when the apply was dispatched (the caller returns the
    /// step); `Some(Err(_))` on validation / autoload failure.
    ///
    /// Shared by op_call_ext (non-tail) and op_call_ext_only (tail). The two
    /// paths differ only in whether a return frame is pushed (non-tail) and
    /// how the BifResult arm advances (`ip += 1` vs `tail_return_step()`);
    /// `is_tail` selects the variant. All validation, arg-list expansion and
    /// module-or-BIF resolution live in `prepare_apply2_dispatch`.
    fn try_intercept_apply2(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || func_name != "apply" || arity != 2 {
            return None;
        }
        let trace_label = if is_tail { "ApplyFunLast" } else { "ApplyFun" };
        match prepare_apply2_dispatch(
            self.process,
            self.proc_ctx.as_deref(),
            &self.cur_module,
            self.bif_table,
            trace_label,
        ) {
            Ok(Apply2Setup::UserCall {
                target_module,
                entry_ip,
            }) => {
                if !is_tail {
                    self.process.call_stack.push(ReturnFrame {
                        return_ip: self.process.ip + 1,
                        return_module: Some(Arc::clone(&self.cur_module)),
                        caller_y_top: self.process.y_top,
                    });
                }
                self.cur_module = target_module;
                self.process.ip = entry_ip;
                Some(Ok(DispatchStep::Continue))
            }
            Ok(Apply2Setup::BifResult { value }) => {
                match value {
                    Ok(BifReturn::Term(result)) => {
                        self.process.x_regs[0] = result;
                        if is_tail {
                            Some(self.tail_return_step())
                        } else {
                            self.process.ip += 1;
                            Some(Ok(DispatchStep::Continue))
                        }
                    }
                    Ok(BifReturn::Trap(future)) => {
                        // BifResult trap in apply_fun closure context.
                        if is_tail {
                            Some(Err(InterpError::UnsupportedInstruction {
                                opcode: 0,
                                name: "trap_from_apply_closure_tail",
                            }))
                        } else {
                            self.process.ip += 1;
                            Some(Err(InterpError::Trapped {
                                resume_ip: self.process.ip,
                                future: DebugFuture(future),
                            }))
                        }
                    }
                    Ok(BifReturn::ApplyFunCall { cont }) => {
                        if is_tail {
                            Some(Err(InterpError::UnsupportedInstruction {
                                opcode: 0,
                                name: "apply_fun_call_from_closure_tail",
                            }))
                        } else {
                            self.process.ip += 1;
                            Some(Err(InterpError::ApplyFunRequested {
                                closure_entry_ip: self.process.ip,
                                resume_ip: self.process.ip,
                                cont: Box::new(cont),
                            }))
                        }
                    }
                    Err(exc) => Some(Err(InterpError::Exception(exc))),
                }
            }
            Ok(Apply2Setup::AutoloadNeeded {
                target_module,
                target_function,
                eff_arity,
            }) => {
                let autoload_possible = self.proc_ctx.is_some()
                    && !self.process.autoload_already_failed(&target_module);
                if autoload_possible {
                    Some(self.signal_autoload(
                        trace_label,
                        target_module,
                        target_function,
                        eff_arity,
                        self.process.x_regs[1].clone(),
                        true,
                    ))
                } else {
                    Some(Err(InterpError::Exception(
                        dreamvm_error::Exception::badfun_no_interner(
                            self.process.x_regs[0].clone(),
                        ),
                    )))
                }
            }
            Err(exc) => Some(Err(InterpError::Exception(exc))),
        }
    }

    /// Try the `erlang:process_info(self(), Key)` execution-state intercept.
    /// Returns `Some(reply)` when the MFA is `process_info/2`, the target is
    /// the current process, and `Key` is one of the execution-state keys the
    /// interpreter answers directly (current_stacktrace / current_function /
    /// current_location -- live call-stack reads only the interp has). Other
    /// keys + cross-process targets return `None` and fall through to the
    /// generic process-BIF dispatch. A.9.
    fn try_process_info_self_intercept(
        &self,
        module_name: &str,
        func_name: &str,
        arity: u32,
    ) -> Option<Term> {
        if module_name != "erlang" || func_name != "process_info" || arity != 2 {
            return None;
        }
        if !process_info_targets_self(&self.process.x_regs[0], &self.process.pid) {
            return None;
        }
        process_info_self_exec_state(
            &self.process.x_regs[1],
            &self.cur_module,
            self.process.ip,
            &self.process.call_stack,
            &self.process.pdict,
        )
    }

    /// Try the `erlang:get_stacktrace/0` intercept.
    ///
    /// Returns `Some(stacktrace)` when `module == "erlang"`, `func == "get_stacktrace"`,
    /// `arity == 0`.  Returns `None` otherwise.
    ///
    /// OTP behaviour: `erlang:get_stacktrace/0` was deprecated in OTP 18 and
    /// removed from the public export surface in OTP 24+ (now in `-removed`).
    /// It returned the stacktrace of the most recently caught exception in the
    /// calling process (`c_p->ftrace` via `build_stacktrace`).  DREAM stores the
    /// equivalent built list in `ProcessImpl::caught_stacktrace` each time
    /// `raise_exception` catches; this intercept returns that field.
    ///
    /// The BIF returns `[]` before any exception has been caught in this process,
    /// which is the OTP-documented default (`erlang.erl` contract).
    fn try_intercept_get_stacktrace(
        &self,
        module_name: &str,
        func_name: &str,
        arity: u32,
    ) -> Option<Term> {
        if module_name != "erlang" || func_name != "get_stacktrace" || arity != 0 {
            return None;
        }
        Some(self.process.caught_stacktrace.clone())
    }

    /// Try the `erlang:hibernate/{0,3}` intercepts. Returns `None` when the
    /// MFA is not a hibernate call; `Some(_)` consumes the call (the caller
    /// returns the inner `Result` directly).
    ///
    /// `op_call_ext` and `op_call_ext_only` both intercept hibernate with
    /// identical semantics: hibernate's stack-discard makes the tail vs
    /// non-tail variants behaviourally indistinguishable. Hoisting the
    /// intercept into one helper keeps the two opcode bodies in sync. See
    /// the inline comments in [`Self::op_call_ext`] for the OTP-28 semantics.
    fn try_intercept_hibernate(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || func_name != "hibernate" {
            return None;
        }
        match dest_arity {
            0 => {
                self.process.x_regs[0] =
                    Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("ok is a valid atom"));
                Some(Ok(DispatchStep::Wait {
                    resume_ip: self.process.ip + 1,
                }))
            }
            3 => Some(
                match resolve_hibernate3(&self.process.x_regs, &self.proc_ctx) {
                    HibernateSetup::Ready {
                        entry_ip,
                        module: target_mod,
                        args,
                    } => {
                        do_hibernate3(
                            self.process,
                            &mut self.cur_module,
                            entry_ip,
                            target_mod,
                            &args,
                        );
                        Ok(DispatchStep::Hibernate {
                            resume_ip: self.process.ip,
                            resume_args: args,
                        })
                    }
                    HibernateSetup::Badarg => {
                        Err(InterpError::Exception(Exception::badarg_no_interner()))
                    }
                    HibernateSetup::SystemLimit => {
                        Err(InterpError::Exception(system_limit_exception()))
                    }
                    HibernateSetup::Undef {
                        module: m,
                        function: f,
                        args,
                    } => {
                        let args_list = vec_to_list_term(args);
                        Err(InterpError::Exception(
                            Exception::undef_with_mfa_no_interner(
                                Term(Repr::Atom(m)),
                                Term(Repr::Atom(f)),
                                args_list,
                            ),
                        ))
                    }
                },
            ),
            _ => None,
        }
    }

    /// call_ext {arity, dest} -- non-tail external call.
    ///
    /// At v0.1 the only supported external targets are registered BIFs.
    /// At v0.2, self.process-aware BIFs (spawn/send/self) are checked as a
    /// fallback when the main BIF table has no match.
    /// Non-BIF external calls (e.g. inter-module calls to user code) are
    /// unsupported and return UnsupportedInstruction.
    /// Opcode helper for [`Instruction::CallExt`] (extracted iter 42 Stage 2).
    fn op_call_ext(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Owned copies so traces and autoload-signal paths can refer
        // to the MFA after a self.cur_module reassignment (which would
        // otherwise invalidate borrows rooted in `dest`).
        let module_name_owned = dest.module.atom().as_str().to_owned();
        let func_name_owned = dest.function.atom().as_str().to_owned();
        let module_name: &str = &module_name_owned;
        let func_name: &str = &func_name_owned;
        let dest_arity: u32 = dest.arity;
        // #ep-5 (Phase 8b): record EVERY CallExt onto the last_calls ring
        // buffer when `save_calls > 0`, regardless of which dispatch path
        // (intercept / BIF / user-module / autoload) the call takes.
        // Recording at the head of op_call_ext makes the ring symmetric
        // across BIF and user-module sites. Fast-path: `None` is the 99%
        // case (same gate as trace_flags).
        if self.process.save_calls_depth.is_some()
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
        {
            let cur_pid = self.process.pid.inner().clone();
            if let Some(proc) = ctx.table.get_mut(&cur_pid) {
                proc.push_last_call(dest.module.clone(), dest.function.clone(), dest_arity);
            }
        }
        let arg_count = *arity as usize;
        // erlang:hibernate/{0,3} intercepts. OTP 28: /0 resumes normally to
        // the caller with `ok` (parks awaiting a message, GC-shrinks the
        // heap, resumes at ip+1); /3 discards the call stack and re-enters
        // via apply(M,F,A) on next message. Shared with op_call_ext_only's
        // tail-call path (stack discard makes them behaviourally identical).
        // OTP: `bif.c` `hibernate_0` / `hibernate_3` -> `erts_hibernate`.
        if let Some(res) = self.try_intercept_hibernate(module_name, func_name, dest.arity) {
            return res;
        }
        // Pdict intercept: erlang:{get,put,erase,get_keys}. All arities are
        // handled here before the BIF table is consulted. The /0 forms have
        // no BIF-table entries. The /1+ forms have BIF-table entries whose
        // registrations are kept for IR-lowering BifRef (get/1) and
        // erlang:is_builtin/3 BEAM compat (get/1, put/2); their bodies are
        // unreachable!() because this intercept always fires first.
        // Helper is shared with op_call_ext_only's tail-call path.
        if module_name == "erlang" && Self::is_pdict_intercept(func_name, dest.arity) {
            self.dispatch_pdict_intercept(func_name, dest.arity);
            self.process.ip += 1;
        } else if let Some(reply) =
            self.try_intercept_get_stacktrace(module_name, func_name, dest.arity)
        {
            // erlang:get_stacktrace/0 intercept (call path).
            self.process.x_regs[0] = reply;
            self.process.ip += 1;
        } else if let Some(reply) =
            self.try_process_info_self_intercept(module_name, func_name, dest.arity)
        {
            // erlang:process_info(self(), Key) intercept (call path). Shared
            // with op_call_ext_only's tail-call path; see helper.
            self.process.x_regs[0] = reply;
            self.process.ip += 1;
        } else if let Some(res) =
            self.try_intercept_apply2(module_name, func_name, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_apply3(module_name, func_name, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_code(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_init(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_net_kernel(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) = self.try_intercept_erl_prim_loader(
            module_name,
            func_name,
            dest_arity,
            dest.arity,
            false,
        ) {
            return res;
        } else if let Some(res) =
            self.try_intercept_file(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) = self.try_intercept_application_controller(
            module_name,
            func_name,
            dest_arity,
            dest.arity,
            false,
        ) {
            return res;
        } else if let Some(res) =
            self.try_intercept_standard_error(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_runtime_bif(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_port(module_name, func_name, dest_arity, dest.arity, false)
        {
            return res;
        } else if let Some(res) = self.try_intercept_persistent_term(
            module_name,
            func_name,
            dest_arity,
            dest.arity,
            false,
        ) {
            return res;
        } else {
            match self.bif_table.lookup(module_name, func_name, dest_arity) {
                Some(bif_ref) => {
                    trace_dispatch(
                        "CallExt",
                        module_name,
                        func_name,
                        dest_arity,
                        DispatchOutcome::Bif,
                    );
                    let args: Vec<Term> = (0..arg_count)
                        .map(|i| self.process.x_regs[i].clone())
                        .collect();
                    // Chain B (f): call_count increment + call trace event.
                    //
                    // call_count must fire unconditionally (regardless of per-process
                    // TRACE_CALLS flag) to match OTP's code-pointer breakpoint model.
                    // `maybe_increment_call_count` has its own fast-path
                    // (SESSIONS_WITH_CALL_COUNT == 0 -> return) so the overhead in
                    // the common no-profiling case is a single relaxed atomic load.
                    //
                    // The per-process TRACE_CALLS guard remains for the more expensive
                    // emit_call_event path (ProcessTable lookup + session walk).
                    //
                    // OTP: `erts/emulator/beam/beam_bp.c` -- `erts_generic_breakpoint`
                    // calls the count breakpoint unconditionally before any per-process
                    // flag check.
                    {
                        use dreamvm_bif_erlang::trace::maybe_increment_call_count;
                        maybe_increment_call_count(module_name, func_name, dest_arity);
                    }
                    if self.process.trace_flags != 0
                        && let Some(ctx) = self.proc_ctx.as_deref_mut()
                    {
                        let cur_pid = self.process.pid.inner().clone();
                        maybe_emit_call_trace(
                            ctx.table,
                            &cur_pid,
                            module_name,
                            func_name,
                            dest_arity,
                            &args,
                        );
                    }
                    // K3: charge the BIF's declared reduction cost,
                    // scaled per policy (the same formula the `#[bif]`
                    // macro applies). OTP's `BUMP_REDS` charges a BIF's
                    // reductions whether it succeeds or raises, so the
                    // charge precedes the result match. A direct
                    // `BifTable::dispatch` BIF previously cost only the 1
                    // reduction of the `CallExt` opcode regardless of its
                    // declared cost; this makes a heavy BIF (e.g.
                    // `ets:select/3`, whose cost is now proportional to
                    // table size -- B5) actually pace the scheduler.
                    let bif_cost = self
                        .bif_table
                        .entry_view(bif_ref)
                        .map(|v| v.cost)
                        .unwrap_or(0);
                    let scaled_cost = bif_cost
                        .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                        .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                        .unwrap_or(0);
                    self.process.charge_reductions(scaled_cost);
                    match self.bif_table.dispatch(bif_ref, &args) {
                        Ok(BifReturn::Term(result)) => {
                            self.process.x_regs[0] = result;
                            // BIF dispatch is synchronous: no call frame was
                            // pushed, so advance past the call_ext like any
                            // other expression-yielding opcode.
                            self.process.ip += 1;
                            // A.3 yield/0 hookup: `erlang:yield/0` is a pure
                            // BIF that returns `true`; its scheduler effect
                            // (force a reschedule) cannot be expressed inside
                            // bif-erlang because `fcalls` lives here on
                            // `ProcessImpl`. Mirror OTP `bif.c` `yield_0` by
                            // zeroing the reduction counter so the next
                            // reduction-boundary check yields the slot.
                            if module_name == "erlang" && func_name == "yield" && dest.arity == 0 {
                                self.process.fcalls = 0;
                            }
                        }
                        Ok(BifReturn::Trap(future)) => {
                            // BIF returned a future: ip+1 is the post-call_ext instruction.
                            return Err(InterpError::Trapped {
                                resume_ip: self.process.ip + 1,
                                future: DebugFuture(future),
                            });
                        }
                        Ok(BifReturn::ApplyFunCall { cont }) => {
                            return Err(InterpError::ApplyFunRequested {
                                closure_entry_ip: self.process.ip,
                                resume_ip: self.process.ip + 1,
                                cont: Box::new(cont),
                            });
                        }
                        Err(exc) => {
                            return Err(InterpError::Exception(exc));
                        }
                    }
                }
                None => {
                    // Fallback 1: self.process-aware BIF table (spawn, send, self, ...).
                    if let Some(ctx) = self.proc_ctx.as_mut() {
                        if let Some(idx) =
                            ctx.process_bif_table
                                .lookup(module_name, func_name, dest.arity)
                        {
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            match ctx.process_bif_table.dispatch(
                                idx,
                                &self.process.pid,
                                &args,
                                ctx.table,
                            ) {
                                Ok(BifReturn::Term(result)) => {
                                    self.process.x_regs[0] = result;
                                    self.process.ip += 1;
                                }
                                Ok(BifReturn::Trap(future)) => {
                                    return Err(InterpError::Trapped {
                                        resume_ip: self.process.ip + 1,
                                        future: DebugFuture(future),
                                    });
                                }
                                Ok(BifReturn::ApplyFunCall { cont }) => {
                                    return Err(InterpError::ApplyFunRequested {
                                        closure_entry_ip: self.process.ip,
                                        resume_ip: self.process.ip + 1,
                                        cont: Box::new(cont),
                                    });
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
                        } else if let Some(idx) = ctx
                            .lists_ho_bif_table
                            .and_then(|t| t.lookup(module_name, func_name, dest.arity))
                        {
                            // Fallback 2a: higher-order lists BIF (A4).
                            // The HO BIF dispatch threads the full
                            // `&mut ProcessBifCtx` (the `BifProcess::Ctx`
                            // GAT) so funs invoked from the HO BIF can
                            // re-enter dispatch_loop with the same self.proc_ctx
                            // (re: spawn/send/ets/etc.).
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            // Copy the &'a ListsHoBifTable reference out so we can
                            // re-borrow `ctx` mutably below.
                            let table: &ListsHoBifTable =
                                ctx.lists_ho_bif_table.expect("lookup matched");
                            let result = table.dispatch::<ProcessImpl<P>>(
                                idx,
                                self.process,
                                Some(ctx),
                                &args,
                            );
                            match result {
                                Ok(result) => {
                                    self.process.x_regs[0] = result;
                                    self.process.ip += 1;
                                }
                                Err(exc) => {
                                    return Err(InterpError::Exception(exc));
                                }
                            }
                        } else if let Some(idx) = ctx
                            .maps_ho_bif_table
                            .and_then(|t| t.lookup(module_name, func_name, dest.arity))
                        {
                            // Fallback 2b: higher-order maps BIF (A4, #54 chunk 4).
                            let outer_resume_ip = self.process.ip + 1;
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            let table: &MapsHoBifTable =
                                ctx.maps_ho_bif_table.expect("lookup matched");
                            let result = table.dispatch::<ProcessImpl<P>>(
                                idx,
                                self.process,
                                Some(ctx),
                                &args,
                            );
                            match result {
                                Ok(BifReturn::Term(result)) => {
                                    self.process.x_regs[0] = result;
                                    self.process.ip = outer_resume_ip;
                                }
                                Ok(BifReturn::ApplyFunCall { cont }) => {
                                    // setup_closure_entry set self.process.ip = closure_entry.
                                    let closure_entry_ip = self.process.ip;
                                    return Err(InterpError::ApplyFunRequested {
                                        closure_entry_ip,
                                        resume_ip: outer_resume_ip,
                                        cont: Box::new(cont),
                                    });
                                }
                                Ok(BifReturn::Trap(_)) => {
                                    unreachable!("maps HO BIFs do not trap")
                                }
                                Err(exc) => {
                                    return Err(InterpError::Exception(exc));
                                }
                            }
                        } else if module_name == "ets" {
                            // Fallback 2c: ETS BIF table (A5; ets:new, ets:insert, ...).
                            let ets_idx = ctx
                                .ets_bif_table
                                .and_then(|t| t.lookup(func_name, dest.arity));
                            if let Some(ets_idx) = ets_idx {
                                if let Some(ets) = ctx.ets_registry.as_mut() {
                                    trace_dispatch(
                                        "CallExt",
                                        module_name,
                                        func_name,
                                        dest_arity,
                                        DispatchOutcome::Bif,
                                    );
                                    let args: Vec<Term> = (0..arg_count)
                                        .map(|i| self.process.x_regs[i].clone())
                                        .collect();
                                    // K3 (B5): the `select`/`match` scan
                                    // family does O(n) work over the table
                                    // ignoring `Limit` as a work bound, so
                                    // charge reductions proportional to the
                                    // table's object count. A `select` over
                                    // a large Presence/Tracker table can no
                                    // longer monopolise a slot silently.
                                    // Captured before dispatch since some
                                    // ops mutate the table (select_delete).
                                    let scan_cost = if is_ets_scan_family(func_name) {
                                        args.first()
                                            .and_then(|tid| ets.item_count_of(tid))
                                            .map(|n| n.min(u32::MAX as u64) as u32)
                                            .unwrap_or(0)
                                    } else {
                                        0
                                    };
                                    let caller_erl = self.process.pid.inner().clone();
                                    match ctx.ets_bif_table.unwrap().dispatch(
                                        ets_idx,
                                        &caller_erl,
                                        &args,
                                        ets,
                                    ) {
                                        Ok(result) => {
                                            self.process.x_regs[0] = result;
                                            let scaled = scan_cost
                                                .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                                                .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                                                .unwrap_or(0);
                                            self.process.charge_reductions(scaled);
                                            self.process.ip += 1;
                                        }
                                        Err(exc) => {
                                            return Err(InterpError::Exception(exc));
                                        }
                                    }
                                } else {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 7, // call_ext
                                        name: "call_ext",
                                    });
                                }
                            } else {
                                // Fallback 2d: ETS HO-BIF table (A5:
                                // ets:foldl/3, ets:foldr/3).
                                //
                                // The table is snapshotted up front while we
                                // hold the `ctx.ets_registry` borrow; that
                                // borrow is then released so the fold fun can
                                // re-enter dispatch with the full `&mut ctx`
                                // (the `BifProcess::Ctx` GAT) and reach
                                // spawn/send/self/other ETS ops. OTP treats
                                // concurrent modification during an ets:foldl
                                // traversal as unspecified (erl_db.c ets_foldl
                                // + safe_fixtable docs), so a fold-start
                                // snapshot is a valid realization.
                                let ho_idx = ctx
                                    .ets_ho_bif_table
                                    .and_then(|t| t.lookup(func_name, dest.arity));
                                if let Some(ho_idx) = ho_idx {
                                    let ho_table = ctx.ets_ho_bif_table.unwrap();
                                    let outer_resume_ip = self.process.ip + 1;
                                    let args: Vec<Term> = (0..arg_count)
                                        .map(|i| self.process.x_regs[i].clone())
                                        .collect();
                                    let caller_erl = self.process.pid.inner().clone();
                                    let (snapshot, fold_kind) = match ctx.ets_registry.as_mut() {
                                        Some(ets) => {
                                            let kind = ho_table.kind(ho_idx);
                                            let tid = &args[2];
                                            let (snap, ek) = match kind {
                                                dreamvm_ets::FoldKind::Left => (
                                                    ets.snapshot_foldl(tid, &caller_erl),
                                                    EtsFoldKind::Left,
                                                ),
                                                dreamvm_ets::FoldKind::Right => (
                                                    ets.snapshot_foldr(tid, &caller_erl),
                                                    EtsFoldKind::Right,
                                                ),
                                            };
                                            (snap, ek)
                                        }
                                        None => {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 7, // call_ext
                                                name: "call_ext",
                                            });
                                        }
                                    };
                                    // Registry borrow released; fold with the
                                    // full ctx so the fun can reach ETS/spawn/send.
                                    let result = match snapshot {
                                        Ok(objects) => ho_table.fold::<ProcessImpl<P>>(
                                            self.process,
                                            Some(ctx),
                                            &args,
                                            objects,
                                            fold_kind,
                                        ),
                                        Err(e) => Err(e.into_exception()),
                                    };
                                    match result {
                                        Ok(BifReturn::Term(result)) => {
                                            self.process.x_regs[0] = result;
                                            self.process.ip = outer_resume_ip;
                                        }
                                        Ok(BifReturn::ApplyFunCall { cont }) => {
                                            // setup_closure_entry set self.process.ip = closure entry.
                                            let closure_entry_ip = self.process.ip;
                                            return Err(InterpError::ApplyFunRequested {
                                                closure_entry_ip,
                                                resume_ip: outer_resume_ip,
                                                cont: Box::new(cont),
                                            });
                                        }
                                        Ok(BifReturn::Trap(_)) => {
                                            unreachable!("ETS fold does not trap")
                                        }
                                        Err(exc) => {
                                            return Err(InterpError::Exception(exc));
                                        }
                                    }
                                } else {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 7, // call_ext
                                        name: "call_ext",
                                    });
                                }
                            }
                        } else {
                            // Fallback 3: cross-module user-code dispatch via
                            // module_table (G1b).
                            //
                            // When the target module is loaded in the VM, push a
                            // cross-module ReturnFrame and switch self.cur_module to
                            // the target. The dispatch loop continues inside the
                            // new module until it hits a Return that restores
                            // self.cur_module back here.
                            //
                            // OTP: the C BEAM makes direct inter-module calls via
                            // the export table pointer. DREAM's IP is module-local
                            // so cross-module calls need an explicit save/restore.
                            //
                            // Clone the target module + function atoms up front (owned),
                            // so the D1b auto-load fallback and the undef-with-MFA
                            // synthesis below do not borrow `dest` (which is tied to
                            // `self.cur_module`) across the `self.cur_module` reassignment in
                            // the dispatched branch.
                            let target_module = dest.module.clone();
                            let target_function = dest.function.clone();
                            let module_present = ctx
                                .module_table
                                .as_ref()
                                .map(|mt| mt.contains_key(&dest.module))
                                .unwrap_or(false);
                            let dispatched = if let Some(ref mt) = ctx.module_table {
                                if let Some(target_mod) = mt.get(&dest.module) {
                                    // Find the exported function.
                                    let entry_label = target_mod
                                        .functions
                                        .iter()
                                        .find(|f| f.name == dest.function && f.arity == dest.arity)
                                        .map(|f| f.entry);
                                    if let Some(lbl) = entry_label {
                                        match target_mod.label_offsets.get(&lbl) {
                                            Some(&entry_ip) => {
                                                trace_dispatch(
                                                    "CallExt",
                                                    module_name,
                                                    func_name,
                                                    dest_arity,
                                                    DispatchOutcome::UserModule,
                                                );
                                                // Chain B (f): call_count + call trace for
                                                // user-module calls.  call_count fires
                                                // unconditionally (OTP beam_bp.c model);
                                                // emit_call_event gated on TRACE_CALLS.
                                                {
                                                    use dreamvm_bif_erlang::trace::maybe_increment_call_count;
                                                    maybe_increment_call_count(
                                                        module_name,
                                                        func_name,
                                                        dest_arity,
                                                    );
                                                }
                                                if self.process.trace_flags != 0 {
                                                    let call_args: Vec<Term> = (0..dest.arity
                                                        as usize)
                                                        .map(|i| self.process.x_regs[i].clone())
                                                        .collect();
                                                    let cur_pid = self.process.pid.inner().clone();
                                                    maybe_emit_call_trace(
                                                        ctx.table,
                                                        &cur_pid,
                                                        module_name,
                                                        func_name,
                                                        dest_arity,
                                                        &call_args,
                                                    );
                                                }
                                                // ep-5: last_calls record now lives at the head of
                                                // op_call_ext (covers BIF + user-module + intercept
                                                // paths symmetrically).
                                                // Push cross-module return frame.
                                                self.process.call_stack.push(ReturnFrame {
                                                    return_ip: self.process.ip + 1,
                                                    return_module: Some(Arc::clone(
                                                        &self.cur_module,
                                                    )),
                                                    caller_y_top: self.process.y_top,
                                                });
                                                self.cur_module = Arc::clone(target_mod);
                                                self.process.ip = entry_ip;
                                                true
                                            }
                                            None => false,
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            if !dispatched {
                                // D1b auto-load hook. Module absent ->
                                // signal a load (the scheduler, or the
                                // apply_fun inline retry, resolves it on
                                // the code path and re-runs this call: OTP
                                // error_handler:undefined_function/3 ->
                                // code:ensure_loaded/1). Module PRESENT but
                                // the export is missing -> a genuine
                                // catchable undef (OTP raises undef after a
                                // successful ensure_loaded when the MFA is
                                // not exported -- never an interpreter
                                // fault / VM crash). S1.
                                if !module_present {
                                    let can_autoload = ctx.code_server.is_some();
                                    return self.signal_autoload(
                                        "CallExt",
                                        target_module.clone(),
                                        target_function.clone(),
                                        dest_arity,
                                        Term(Repr::Int(dest_arity as i64)),
                                        can_autoload,
                                    );
                                }
                                // Check process_flag(error_handler, M) before raising undef.
                                //
                                // OTP: `call_error_handler` in `beam_emu.c` / `beam_common.c`
                                // reads `c_p->u.error_handler` (set by `process_flag_2`
                                // `am_error_handler` arm) and dispatches to
                                // `ErrorHandler:undefined_function(Mod, Fun, Args)`.
                                // If that dispatch also fails (the handler is not loaded),
                                // fall through to the ordinary undef exception.
                                let error_handler_module: Option<AtomIndex> = self
                                    .proc_ctx
                                    .as_ref()
                                    .and_then(|c| c.table.get(self.process.pid.inner()))
                                    .and_then(|proc| proc.flags.error_handler.clone());

                                let undef_fn_idx: AtomIndex = {
                                    use std::sync::OnceLock;
                                    static UF_IDX: OnceLock<AtomIndex> = OnceLock::new();
                                    UF_IDX
                                        .get_or_init(|| {
                                            let atom = erly_symbols::Atom::from_utf8(
                                                b"undefined_function",
                                            )
                                            .expect("static");
                                            AtomIndex::pack(atom, 0, 0)
                                        })
                                        .clone()
                                };

                                let handler_mod_arc: Option<Arc<DreamModule>> =
                                    error_handler_module.as_ref().and_then(|h| {
                                        self.proc_ctx
                                            .as_ref()
                                            .and_then(|c| c.module_table.as_ref())
                                            .and_then(|mt| mt.get(h).cloned())
                                    });

                                let dispatched_to_handler =
                                    if let Some(handler_mod) = handler_mod_arc {
                                        // Find `undefined_function/3` entry in the handler module.
                                        let entry_ip = handler_mod
                                            .functions
                                            .iter()
                                            .find(|f| f.name == undef_fn_idx && f.arity == 3)
                                            .and_then(|f| handler_mod.label_offsets.get(&f.entry))
                                            .copied();
                                        if let Some(ip) = entry_ip {
                                            // Build Args list for undefined_function(Mod, Fun, Args).
                                            let args_list = self.args_list_for_undef(dest_arity);
                                            // Push return frame, switch to handler module.
                                            self.process.call_stack.push(ReturnFrame {
                                                return_ip: self.process.ip + 1,
                                                return_module: Some(Arc::clone(&self.cur_module)),
                                                caller_y_top: self.process.y_top,
                                            });
                                            self.cur_module = handler_mod;
                                            self.process.ip = ip;
                                            // X[0] = Module, X[1] = Function, X[2] = Args.
                                            self.process.x_regs[0] =
                                                Term(Repr::Atom(target_module.clone()));
                                            self.process.x_regs[1] =
                                                Term(Repr::Atom(target_function.clone()));
                                            self.process.x_regs[2] = args_list;
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    };

                                if dispatched_to_handler {
                                    // error_handler dispatch succeeded; continue the dispatch loop.
                                    // The handler will be called on the next iteration.
                                } else {
                                    trace_dispatch(
                                        "CallExt",
                                        module_name,
                                        func_name,
                                        dest_arity,
                                        DispatchOutcome::Undef,
                                    );
                                    return Err(InterpError::Exception(
                                        Exception::undef_with_mfa_no_interner(
                                            Term(Repr::Atom(target_module)),
                                            Term(Repr::Atom(target_function)),
                                            self.args_list_for_undef(dest_arity),
                                        ),
                                    ));
                                }
                            }
                        }
                    } else {
                        // No self.proc_ctx (we are inside the recursive
                        // dispatch_loop spawned by `apply_fun`). Fall
                        // back to the module_table stashed on the
                        // self.process at first dispatch_loop entry so
                        // cross-module user-code calls inside fun
                        // bodies still dispatch (G1d: supervisor's
                        // `Start` fun calls gen_server:start_link/...).
                        //
                        // Static BIF table was already consulted by
                        // the outer match arm above; this branch only
                        // handles cross-module user code.
                        let target_module = dest.module.clone();
                        let target_function = dest.function.clone();
                        let module_present = self
                            .process
                            .module_table
                            .as_ref()
                            .map(|mt| mt.contains_key(&dest.module))
                            .unwrap_or(false);
                        let dispatched = if let Some(mt) =
                            self.process.module_table.as_ref().map(Arc::clone)
                        {
                            if let Some(target_mod) = mt.get(&dest.module).cloned() {
                                let entry_label = target_mod
                                    .functions
                                    .iter()
                                    .find(|f| f.name == dest.function && f.arity == dest.arity)
                                    .map(|f| f.entry);
                                if let Some(lbl) = entry_label {
                                    if let Some(&entry_ip) = target_mod.label_offsets.get(&lbl) {
                                        trace_dispatch(
                                            "CallExt",
                                            module_name,
                                            func_name,
                                            dest_arity,
                                            DispatchOutcome::UserModule,
                                        );
                                        self.process.call_stack.push(ReturnFrame {
                                            return_ip: self.process.ip + 1,
                                            return_module: Some(Arc::clone(&self.cur_module)),
                                            caller_y_top: self.process.y_top,
                                        });
                                        self.cur_module = target_mod;
                                        self.process.ip = entry_ip;
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if !dispatched {
                            // D1b: this is the self.proc_ctx-absent dispatch
                            // loop -- no code server is reachable here, so
                            // no auto-load can be satisfied. (`apply_fun`
                            // with a ctx threads it into the inner loop, so
                            // a ctx-bearing closure body takes the ctx-path
                            // above; this no-ctx arm is the standalone /
                            // unit-test path.) Module absent -> undef;
                            // module present but no export -> undef (S1).
                            if !module_present {
                                return self.signal_autoload(
                                    "CallExt",
                                    target_module.clone(),
                                    target_function.clone(),
                                    dest_arity,
                                    Term(Repr::Int(dest_arity as i64)),
                                    false,
                                );
                            }
                            trace_dispatch(
                                "CallExt",
                                module_name,
                                func_name,
                                dest_arity,
                                DispatchOutcome::Undef,
                            );
                            return Err(InterpError::Exception(
                                Exception::undef_with_mfa_no_interner(
                                    Term(Repr::Atom(target_module)),
                                    Term(Repr::Atom(target_function)),
                                    self.args_list_for_undef(dest_arity),
                                ),
                            ));
                        }
                    }
                }
            }
        } // close pdict-intercept else block
        Ok(DispatchStep::Continue)
    }

    /// call_ext_only {arity, dest} -- tail external call (+ call_ext_last).
    ///
    /// Same BIF dispatch as call_ext but without pushing a return frame
    /// (tail call). At v0.2, self.process-aware BIFs are checked as a fallback
    /// when the main BIF table has no match.
    /// Opcode helper for [`Instruction::CallExtOnly`] (extracted iter 42 Stage 2).
    fn op_call_ext_only(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Owned copies so traces and autoload-signal paths can refer
        // to the MFA after a self.cur_module reassignment (which would
        // otherwise invalidate borrows rooted in `dest`).
        let module_name_owned = dest.module.atom().as_str().to_owned();
        let func_name_owned = dest.function.atom().as_str().to_owned();
        let module_name: &str = &module_name_owned;
        let func_name: &str = &func_name_owned;
        let dest_arity: u32 = dest.arity;
        let arg_count = *arity as usize;
        // erlang:hibernate/{0,3} intercepts (tail-call form). Hibernate's
        // stack-discard makes tail vs non-tail behaviourally identical;
        // the helper is shared with op_call_ext.
        if let Some(res) = self.try_intercept_hibernate(module_name, func_name, dest.arity) {
            return res;
        }
        // Pdict intercept (tail-call path): shared dispatch with CallExt;
        // tail-form pops the call stack same as Return.
        if module_name == "erlang" && Self::is_pdict_intercept(func_name, dest.arity) {
            self.dispatch_pdict_intercept(func_name, dest.arity);
            return self.tail_return_step();
        } else if let Some(reply) =
            self.try_intercept_get_stacktrace(module_name, func_name, dest.arity)
        {
            // erlang:get_stacktrace/0 intercept (tail-call path).
            self.process.x_regs[0] = reply;
            return self.tail_return_step();
        } else if let Some(reply) =
            self.try_process_info_self_intercept(module_name, func_name, dest.arity)
        {
            // erlang:process_info(self(), Key) intercept (tail-call path).
            // Shared with op_call_ext; tail pops same as Return.
            self.process.x_regs[0] = reply;
            return self.tail_return_step();
        } else if let Some(res) =
            self.try_intercept_apply2(module_name, func_name, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_apply3(module_name, func_name, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_code(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_init(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_net_kernel(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_erl_prim_loader(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_file(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) = self.try_intercept_application_controller(
            module_name,
            func_name,
            dest_arity,
            dest.arity,
            true,
        ) {
            return res;
        } else if let Some(res) =
            self.try_intercept_standard_error(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_runtime_bif(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_port(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else if let Some(res) =
            self.try_intercept_persistent_term(module_name, func_name, dest_arity, dest.arity, true)
        {
            return res;
        } else {
            match self.bif_table.lookup(module_name, func_name, dest_arity) {
                Some(bif_ref) => {
                    trace_dispatch(
                        "CallExtOnly",
                        module_name,
                        func_name,
                        dest_arity,
                        DispatchOutcome::Bif,
                    );
                    let args: Vec<Term> = (0..arg_count)
                        .map(|i| self.process.x_regs[i].clone())
                        .collect();
                    // K3: charge the BIF's declared reduction cost (see the
                    // CallExt arm). OTP charges BIF reductions on both the
                    // call and tail-call forms.
                    let bif_cost = self
                        .bif_table
                        .entry_view(bif_ref)
                        .map(|v| v.cost)
                        .unwrap_or(0);
                    let scaled_cost = bif_cost
                        .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                        .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                        .unwrap_or(0);
                    self.process.charge_reductions(scaled_cost);
                    match self.bif_table.dispatch(bif_ref, &args) {
                        Ok(BifReturn::Term(result)) => {
                            self.process.x_regs[0] = result;
                            // A.3 yield/0 hookup (tail-call form): zero the
                            // reduction counter so the next reduction-boundary
                            // check yields the slot. See the CallExt arm for
                            // the full rationale (OTP `bif.c` `yield_0`).
                            if module_name == "erlang" && func_name == "yield" && dest.arity == 0 {
                                self.process.fcalls = 0;
                            }
                            // Tail call: pop the return frame (same as Return opcode).
                            match self.process.call_stack.pop() {
                                Some(frame) => {
                                    // apply_fun barrier: a closure body whose
                                    // final action is a tail BIF call pops the
                                    // sentinel here -> return the result to
                                    // apply_fun, never load the sentinel IP.
                                    if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                                        if !self.process.pending_apply_fun.is_empty() {
                                            let closure_result = self.process.x_regs[0].clone();
                                            return self.handle_sentinel_with_pending_apply_fun(
                                                closure_result,
                                            );
                                        }
                                        return Ok(DispatchStep::Halt(
                                            self.process.x_regs[0].clone(),
                                        ));
                                    }
                                    tracing::trace!(
                                        target: "dreamvm_interp::tail_return",
                                        pid = self.process.pid.0.id(),
                                        bif_module = module_name,
                                        bif_function = func_name,
                                        bif_arity = dest.arity,
                                        from = self.cur_module.name.atom().as_str(),
                                        to_ip = frame.return_ip,
                                        to_mod = frame
                                            .return_module
                                            .as_ref()
                                            .map(|m| m.name.atom().as_str()),
                                        "tail_return_bif",
                                    );
                                    self.process.y_top = frame.caller_y_top;
                                    self.process.ip = frame.return_ip;
                                    if let Some(cm) = frame.return_module {
                                        self.cur_module = cm;
                                    }
                                }
                                None => {
                                    return Ok(DispatchStep::Halt(self.process.x_regs[0].clone()));
                                }
                            }
                        }
                        Ok(BifReturn::Trap(future)) => {
                            // Tail BIF trap: pop the caller's frame and resume there.
                            // Same sentinel / empty-stack edge cases as the Term arm above.
                            match self.process.call_stack.pop() {
                                Some(frame) if frame.return_ip == APPLY_FUN_RETURN_SENTINEL => {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 0,
                                        name: "trap_from_top_level_tail_call",
                                    });
                                }
                                Some(frame) => {
                                    self.process.y_top = frame.caller_y_top;
                                    self.process.ip = frame.return_ip;
                                    if let Some(cm) = frame.return_module {
                                        self.cur_module = cm;
                                    }
                                    return Err(InterpError::Trapped {
                                        resume_ip: self.process.ip,
                                        future: DebugFuture(future),
                                    });
                                }
                                None => {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 0,
                                        name: "trap_from_top_level_tail_call",
                                    });
                                }
                            }
                        }
                        Ok(BifReturn::ApplyFunCall { cont }) => {
                            // Tail HO BIF: pop frame, mirror Trap arm.
                            match self.process.call_stack.pop() {
                                Some(frame) if frame.return_ip == APPLY_FUN_RETURN_SENTINEL => {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 0,
                                        name: "apply_fun_call_from_tail_call_sentinel",
                                    });
                                }
                                Some(frame) => {
                                    self.process.y_top = frame.caller_y_top;
                                    self.process.ip = frame.return_ip;
                                    if let Some(cm) = frame.return_module {
                                        self.cur_module = cm;
                                    }
                                    return Err(InterpError::ApplyFunRequested {
                                        closure_entry_ip: self.process.ip,
                                        resume_ip: self.process.ip,
                                        cont: Box::new(cont),
                                    });
                                }
                                None => {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 0,
                                        name: "apply_fun_call_from_tail_call_empty_stack",
                                    });
                                }
                            }
                        }
                        Err(exc) => {
                            return Err(InterpError::Exception(exc));
                        }
                    }
                }
                None => {
                    // Fallback 1: self.process-aware BIF table (spawn, send, self, ...).
                    if let Some(ctx) = self.proc_ctx.as_mut() {
                        if let Some(idx) =
                            ctx.process_bif_table
                                .lookup(module_name, func_name, dest.arity)
                        {
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            match ctx.process_bif_table.dispatch(
                                idx,
                                &self.process.pid,
                                &args,
                                ctx.table,
                            ) {
                                Ok(BifReturn::Term(result)) => {
                                    self.process.x_regs[0] = result;
                                    // Tail: pop same as Return. Must honour
                                    // APPLY_FUN_RETURN_SENTINEL -- a closure
                                    // body whose final action is a tail
                                    // self.process-BIF call (e.g. `fun(M) -> ets:insert(...) end`
                                    // in code_server:init/3's pre_loaded
                                    // foreach) pops the sentinel here.
                                    // Loading sentinel as `self.process.ip` would
                                    // surface as `InstructionPointerOutOfRange`
                                    // (the iter-36 wedge surface).
                                    match self.process.call_stack.pop() {
                                        Some(frame)
                                            if frame.return_ip == APPLY_FUN_RETURN_SENTINEL =>
                                        {
                                            ctx.signal_wakeups
                                                .extend(ctx.table.take_pending_wakeups());
                                            if !self.process.pending_apply_fun.is_empty() {
                                                let closure_result = self.process.x_regs[0].clone();
                                                return self
                                                    .handle_sentinel_with_pending_apply_fun(
                                                        closure_result,
                                                    );
                                            }
                                            return Ok(DispatchStep::Halt(
                                                self.process.x_regs[0].clone(),
                                            ));
                                        }
                                        Some(frame) => {
                                            self.process.y_top = frame.caller_y_top;
                                            self.process.ip = frame.return_ip;
                                            if let Some(cm) = frame.return_module {
                                                self.cur_module = cm;
                                            }
                                        }
                                        None => {
                                            // Drain before returning.
                                            ctx.signal_wakeups
                                                .extend(ctx.table.take_pending_wakeups());
                                            return Ok(DispatchStep::Halt(
                                                self.process.x_regs[0].clone(),
                                            ));
                                        }
                                    }
                                }
                                Ok(BifReturn::Trap(future)) => {
                                    // Tail process-BIF trap: pop frame and resume
                                    // at the caller's return IP (same frame-pop
                                    // logic as the Term arm above).
                                    match self.process.call_stack.pop() {
                                        Some(frame)
                                            if frame.return_ip == APPLY_FUN_RETURN_SENTINEL =>
                                        {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 0,
                                                name: "trap_from_top_level_tail_call",
                                            });
                                        }
                                        Some(frame) => {
                                            self.process.y_top = frame.caller_y_top;
                                            self.process.ip = frame.return_ip;
                                            if let Some(cm) = frame.return_module {
                                                self.cur_module = cm;
                                            }
                                            return Err(InterpError::Trapped {
                                                resume_ip: self.process.ip,
                                                future: DebugFuture(future),
                                            });
                                        }
                                        None => {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 0,
                                                name: "trap_from_top_level_tail_call",
                                            });
                                        }
                                    }
                                }
                                Ok(BifReturn::ApplyFunCall { cont }) => {
                                    // Tail process-BIF HO call: mirror Trap arm.
                                    match self.process.call_stack.pop() {
                                        Some(frame)
                                            if frame.return_ip == APPLY_FUN_RETURN_SENTINEL =>
                                        {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 0,
                                                name: "apply_fun_call_from_tail_sentinel",
                                            });
                                        }
                                        Some(frame) => {
                                            self.process.y_top = frame.caller_y_top;
                                            self.process.ip = frame.return_ip;
                                            if let Some(cm) = frame.return_module {
                                                self.cur_module = cm;
                                            }
                                            return Err(InterpError::ApplyFunRequested {
                                                closure_entry_ip: self.process.ip,
                                                resume_ip: self.process.ip,
                                                cont: Box::new(cont),
                                            });
                                        }
                                        None => {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 0,
                                                name: "apply_fun_call_from_tail_empty_stack",
                                            });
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
                        } else if let Some(idx) = ctx
                            .lists_ho_bif_table
                            .and_then(|t| t.lookup(module_name, func_name, dest.arity))
                        {
                            // Fallback 2a: higher-order lists BIF (tail, A4).
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            let table: &ListsHoBifTable =
                                ctx.lists_ho_bif_table.expect("lookup matched");
                            let result = table.dispatch::<ProcessImpl<P>>(
                                idx,
                                self.process,
                                Some(ctx),
                                &args,
                            );
                            match result {
                                Ok(result) => {
                                    self.process.x_regs[0] = result;
                                    return self.tail_return_step();
                                }
                                Err(exc) => {
                                    return Err(InterpError::Exception(exc));
                                }
                            }
                        } else if let Some(idx) = ctx
                            .maps_ho_bif_table
                            .and_then(|t| t.lookup(module_name, func_name, dest.arity))
                        {
                            // Fallback 2b: higher-order maps BIF (tail, A4, #54 chunk 4).
                            // For tail calls, `outer_resume_ip` is the return frame's ip
                            // (whatever tail_return_step would return to). Pop the frame
                            // now to get outer_resume_ip, then dispatch.
                            let outer_resume_ip = match self.process.call_stack.last() {
                                Some(frame) if frame.return_ip != APPLY_FUN_RETURN_SENTINEL => {
                                    frame.return_ip
                                }
                                _ => self.process.ip + 1, // Top-level or sentinel: use post-bif ip.
                            };
                            let args: Vec<Term> = (0..arg_count)
                                .map(|i| self.process.x_regs[i].clone())
                                .collect();
                            let table: &MapsHoBifTable =
                                ctx.maps_ho_bif_table.expect("lookup matched");
                            let result = table.dispatch::<ProcessImpl<P>>(
                                idx,
                                self.process,
                                Some(ctx),
                                &args,
                            );
                            match result {
                                Ok(BifReturn::Term(result)) => {
                                    self.process.x_regs[0] = result;
                                    return self.tail_return_step();
                                }
                                Ok(BifReturn::ApplyFunCall { cont }) => {
                                    // setup_closure_entry set self.process.ip = closure entry.
                                    let closure_entry_ip = self.process.ip;
                                    return Err(InterpError::ApplyFunRequested {
                                        closure_entry_ip,
                                        resume_ip: outer_resume_ip,
                                        cont: Box::new(cont),
                                    });
                                }
                                Ok(BifReturn::Trap(_)) => {
                                    unreachable!("maps HO BIFs do not trap")
                                }
                                Err(exc) => {
                                    return Err(InterpError::Exception(exc));
                                }
                            }
                        } else if module_name == "ets" {
                            // Fallback 2c: ETS BIF table (tail, A5).
                            let ets_idx = ctx
                                .ets_bif_table
                                .and_then(|t| t.lookup(func_name, dest.arity));
                            if let Some(ets_idx) = ets_idx {
                                if let Some(ets) = ctx.ets_registry.as_mut() {
                                    trace_dispatch(
                                        "CallExtOnly",
                                        module_name,
                                        func_name,
                                        dest_arity,
                                        DispatchOutcome::Bif,
                                    );
                                    let args: Vec<Term> = (0..arg_count)
                                        .map(|i| self.process.x_regs[i].clone())
                                        .collect();
                                    let caller_erl = self.process.pid.inner().clone();
                                    match ctx.ets_bif_table.unwrap().dispatch(
                                        ets_idx,
                                        &caller_erl,
                                        &args,
                                        ets,
                                    ) {
                                        Ok(result) => {
                                            self.process.x_regs[0] = result;
                                            // Tail: pop same as Return.
                                            // Sentinel-aware (see the
                                            // process_bif arm above).
                                            return self.tail_return_step();
                                        }
                                        Err(exc) => {
                                            return Err(InterpError::Exception(exc));
                                        }
                                    }
                                } else {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 78, // call_ext_only
                                        name: "call_ext_only",
                                    });
                                }
                            } else {
                                // Fallback 2d: ETS HO-BIF table (tail, A5:
                                // ets:foldl/3, ets:foldr/3). Snapshot the table
                                // while holding the registry borrow, release it,
                                // then fold with the full ctx so the fun can
                                // reach ETS/spawn/send. See the CallExt arm for
                                // the OTP snapshot-semantics rationale.
                                let ho_idx = ctx
                                    .ets_ho_bif_table
                                    .and_then(|t| t.lookup(func_name, dest.arity));
                                if let Some(ho_idx) = ho_idx {
                                    let ho_table = ctx.ets_ho_bif_table.unwrap();
                                    // For tail calls, outer_resume_ip is the caller's return ip.
                                    let outer_resume_ip = match self.process.call_stack.last() {
                                        Some(frame)
                                            if frame.return_ip != APPLY_FUN_RETURN_SENTINEL =>
                                        {
                                            frame.return_ip
                                        }
                                        _ => self.process.ip + 1,
                                    };
                                    let args: Vec<Term> = (0..arg_count)
                                        .map(|i| self.process.x_regs[i].clone())
                                        .collect();
                                    let caller_erl = self.process.pid.inner().clone();
                                    let (snapshot, fold_kind) = match ctx.ets_registry.as_mut() {
                                        Some(ets) => {
                                            let kind = ho_table.kind(ho_idx);
                                            let tid = &args[2];
                                            let (snap, ek) = match kind {
                                                dreamvm_ets::FoldKind::Left => (
                                                    ets.snapshot_foldl(tid, &caller_erl),
                                                    EtsFoldKind::Left,
                                                ),
                                                dreamvm_ets::FoldKind::Right => (
                                                    ets.snapshot_foldr(tid, &caller_erl),
                                                    EtsFoldKind::Right,
                                                ),
                                            };
                                            (snap, ek)
                                        }
                                        None => {
                                            return Err(InterpError::UnsupportedInstruction {
                                                opcode: 78, // call_ext_only
                                                name: "call_ext_only",
                                            });
                                        }
                                    };
                                    let result = match snapshot {
                                        Ok(objects) => ho_table.fold::<ProcessImpl<P>>(
                                            self.process,
                                            Some(ctx),
                                            &args,
                                            objects,
                                            fold_kind,
                                        ),
                                        Err(e) => Err(e.into_exception()),
                                    };
                                    match result {
                                        Ok(BifReturn::Term(result)) => {
                                            self.process.x_regs[0] = result;
                                            // Tail: pop same as Return.
                                            // Sentinel-aware (see the
                                            // process_bif arm above).
                                            return self.tail_return_step();
                                        }
                                        Ok(BifReturn::ApplyFunCall { cont }) => {
                                            let closure_entry_ip = self.process.ip;
                                            return Err(InterpError::ApplyFunRequested {
                                                closure_entry_ip,
                                                resume_ip: outer_resume_ip,
                                                cont: Box::new(cont),
                                            });
                                        }
                                        Ok(BifReturn::Trap(_)) => {
                                            unreachable!("ETS fold does not trap")
                                        }
                                        Err(exc) => {
                                            return Err(InterpError::Exception(exc));
                                        }
                                    }
                                } else {
                                    return Err(InterpError::UnsupportedInstruction {
                                        opcode: 78, // call_ext_only
                                        name: "call_ext_only",
                                    });
                                }
                            }
                        } else {
                            // Fallback 3: cross-module user-code dispatch via
                            // module_table (G1b). Tail-call variant: no new
                            // return frame is pushed; just switch self.cur_module.
                            // Clone the target atom up front -- see the non-tail
                            // CallExt arm for the borrow rationale (D1b).
                            let target_module = dest.module.clone();
                            let target_function = dest.function.clone();
                            let module_present = ctx
                                .module_table
                                .as_ref()
                                .map(|mt| mt.contains_key(&dest.module))
                                .unwrap_or(false);
                            let dispatched = if let Some(ref mt) = ctx.module_table {
                                if let Some(target_mod) = mt.get(&dest.module) {
                                    let entry_label = target_mod
                                        .functions
                                        .iter()
                                        .find(|f| f.name == dest.function && f.arity == dest.arity)
                                        .map(|f| f.entry);
                                    if let Some(lbl) = entry_label {
                                        match target_mod.label_offsets.get(&lbl) {
                                            Some(&entry_ip) => {
                                                trace_dispatch(
                                                    "CallExtOnly",
                                                    module_name,
                                                    func_name,
                                                    dest_arity,
                                                    DispatchOutcome::UserModule,
                                                );
                                                // Tail call: swap self.cur_module without
                                                // touching the call stack (the existing
                                                // return frame already points back to the
                                                // right place).
                                                self.cur_module = Arc::clone(target_mod);
                                                self.process.ip = entry_ip;
                                                true
                                            }
                                            None => false,
                                        }
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            if !dispatched {
                                // D1b auto-load hook (tail-call). resume_ip
                                // is this CallExtOnly so the load + re-run
                                // re-executes the tail call. Module present
                                // but no export -> catchable undef (S1).
                                if !module_present {
                                    let can_autoload = ctx.code_server.is_some();
                                    return self.signal_autoload(
                                        "CallExtOnly",
                                        target_module.clone(),
                                        target_function.clone(),
                                        dest_arity,
                                        Term(Repr::Int(dest_arity as i64)),
                                        can_autoload,
                                    );
                                }
                                trace_dispatch(
                                    "CallExtOnly",
                                    module_name,
                                    func_name,
                                    dest_arity,
                                    DispatchOutcome::Undef,
                                );
                                return Err(InterpError::Exception(
                                    Exception::undef_with_mfa_no_interner(
                                        Term(Repr::Atom(target_module)),
                                        Term(Repr::Atom(target_function)),
                                        self.args_list_for_undef(dest_arity),
                                    ),
                                ));
                            }
                        }
                    } else {
                        // No self.proc_ctx: recursive dispatch_loop spawned
                        // by `apply_fun`. Fall back to `self.process.module_table`
                        // for cross-module tail dispatch so a fun body
                        // can tail-call user code in another module.
                        let target_module = dest.module.clone();
                        let target_function = dest.function.clone();
                        let module_present = self
                            .process
                            .module_table
                            .as_ref()
                            .map(|mt| mt.contains_key(&dest.module))
                            .unwrap_or(false);
                        let dispatched = if let Some(mt) =
                            self.process.module_table.as_ref().map(Arc::clone)
                        {
                            if let Some(target_mod) = mt.get(&dest.module).cloned() {
                                let entry_label = target_mod
                                    .functions
                                    .iter()
                                    .find(|f| f.name == dest.function && f.arity == dest.arity)
                                    .map(|f| f.entry);
                                if let Some(lbl) = entry_label {
                                    if let Some(&entry_ip) = target_mod.label_offsets.get(&lbl) {
                                        trace_dispatch(
                                            "CallExtOnly",
                                            module_name,
                                            func_name,
                                            dest_arity,
                                            DispatchOutcome::UserModule,
                                        );
                                        // Tail call: NO return frame push.
                                        self.cur_module = target_mod;
                                        self.process.ip = entry_ip;
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if !dispatched {
                            // D1b: self.proc_ctx-absent (standalone / unit-test)
                            // tail call -- no code server reachable, so no
                            // auto-load. Absent or no-export both -> undef.
                            if !module_present {
                                return self.signal_autoload(
                                    "CallExtOnly",
                                    target_module.clone(),
                                    target_function.clone(),
                                    dest_arity,
                                    Term(Repr::Int(dest_arity as i64)),
                                    false,
                                );
                            }
                            trace_dispatch(
                                "CallExtOnly",
                                module_name,
                                func_name,
                                dest_arity,
                                DispatchOutcome::Undef,
                            );
                            return Err(InterpError::Exception(
                                Exception::undef_with_mfa_no_interner(
                                    Term(Repr::Atom(target_module)),
                                    Term(Repr::Atom(target_function)),
                                    self.args_list_for_undef(dest_arity),
                                ),
                            ));
                        }
                    }
                }
            }
        } // close pdict-intercept else block
        Ok(DispatchStep::Continue)
    }

    /// allocate {stack_need, live}
    /// Opcode helper for [`Instruction::Allocate`] (extracted iter 42 Stage 2).
    fn op_allocate(
        &mut self,
        stack_need: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // `live` is unused at v0.1. At v0.2 it will be wired for GC
        // root-set pruning: only X[0..live] need to be traced after
        // the allocation point. The field is carried in the IR so the
        // v0.2 GC integration can read it without an IR change.
        let need = *stack_need as usize;
        let new_top = self.process.y_top + need;
        // Slots in [y_top..new_top] become live; OTP's Allocate gives
        // fresh (undefined) stack slots -- DREAM initialises them to Nil.
        // Any existing latent data in the buffer above the old watermark
        // is overwritten: Allocate always starts a new logical frame.
        if self.process.y_stack.len() < new_top {
            self.process.y_stack.resize(new_top, Term(Repr::Nil));
        } else {
            // Buffer is large enough (latent slots); reset the newly-live
            // range to Nil to match OTP's "clean frame" guarantee.
            for slot in &mut self.process.y_stack[self.process.y_top..new_top] {
                *slot = Term(Repr::Nil);
            }
        }
        self.process.y_top = new_top;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// deallocate {n}
    /// Opcode helper for [`Instruction::Deallocate`] (extracted iter 42 Stage 2).
    fn op_deallocate(
        &mut self,
        n: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Move the watermark down; do NOT truncate y_stack so latent data
        // above y_top is preserved for outer-catch restoration.
        self.process.y_top = self.process.y_top.saturating_sub(*n as usize);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// is_eq_exact {fail, a, b}
    /// Opcode helper for [`Instruction::IsEqExact`] (extracted iter 42 Stage 2).
    fn op_is_eq_exact(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_eq_exact(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_ge {fail, a, b}
    /// Opcode helper for [`Instruction::IsGe`] (extracted iter 42 Stage 2).
    fn op_is_ge(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_ge(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_lt {fail, a, b} -- branch to fail if a >= b.
    /// Opcode helper for [`Instruction::IsLt`] (extracted iter 42 Stage 2).
    fn op_is_lt(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_lt(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_integer {fail, src}
    /// Opcode helper for [`Instruction::IsInteger`] (extracted iter 42 Stage 2).
    fn op_is_integer(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_integer(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_atom {fail, src}
    /// Opcode helper for [`Instruction::IsAtom`] (extracted iter 42 Stage 2).
    fn op_is_atom(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_atom(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// gc_bif2 {fail, live, bif, a, b, dst}
    /// Opcode helper for [`Instruction::GcBif2`] (extracted iter 42 Stage 2).
    fn op_gc_bif2(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Defensive: pdict BIFs (`put/2` etc.) are NOT `gcbif` per OTP's
        // `bif.tab` -- the compiler should never lower them onto this
        // path. If a future OTP version or an IR-lowering bug ever does
        // route one here, the BifTable stub silently returns `undefined`
        // and `proc_lib:init_p`-style `put('$ancestors', ...)` becomes
        // a no-op again (the iter-43 bug). Catch the misrouting in
        // debug builds before it silently corrupts a boot.
        assert!(
            !self.is_pdict_bif(*bif),
            "GcBif2 dispatched a pdict BIF -- pdict ops are not gcbif per OTP bif.tab; \
             see Dispatcher::is_pdict_bif + try_pdict_bif_2 (iter 43)"
        );
        assert!(
            self.bif_table.entry_view(*bif).map(|v| v.arity) == Some(2),
            "GcBif2 dispatched a non-2-arity BIF"
        );
        let av = eval_operand(a, self.process)?;
        let bv = eval_operand(b, self.process)?;
        match self.bif_table.dispatch(*bif, &[av, bv]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                // New path (chunk 3): BIF returned a future directly.
                // resume_ip is ip+1 (past this gc_bif2 instruction).
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                // gc_bif2 dispatches pure BIFs; no HO BIF emits ApplyFunCall
                // here in chunks 1-3. Wire the arm so the match is exhaustive.
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// gc_bif1 {fail, live, bif, a, dst}
    /// Opcode helper for [`Instruction::GcBif1`] (extracted iter 42 Stage 2).
    fn op_gc_bif1(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Defensive: pdict BIFs (`get/1`, `erase/1`, `get_keys/1`) are
        // NOT `gcbif` per OTP's `bif.tab`. See `op_gc_bif2` for the
        // full rationale and the iter-43 bug class this guards against.
        assert!(
            !self.is_pdict_bif(*bif),
            "GcBif1 dispatched a pdict BIF -- pdict ops are not gcbif per OTP bif.tab; \
             see Dispatcher::is_pdict_bif + try_pdict_bif_1 (iter 43)"
        );
        assert!(
            self.bif_table.entry_view(*bif).map(|v| v.arity) == Some(1),
            "GcBif1 dispatched a non-1-arity BIF"
        );
        let av = eval_operand(a, self.process)?;
        match self.bif_table.dispatch(*bif, &[av]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// gc_bif3 {fail, live, bif, a, b, c, dst}
    /// Opcode helper for [`Instruction::GcBif3`] (Phase 4 iter 51).
    #[allow(clippy::too_many_arguments)]
    fn op_gc_bif3(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        c: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        assert!(
            !self.is_pdict_bif(*bif),
            "GcBif3 dispatched a pdict BIF -- pdict ops are not gcbif per OTP bif.tab"
        );
        assert!(
            self.bif_table.entry_view(*bif).map(|v| v.arity) == Some(3),
            "GcBif3 dispatched a non-3-arity BIF -- the lowerer must \
             register only arity-3 BIFs as gc_bif3 targets"
        );
        let av = eval_operand(a, self.process)?;
        let bv = eval_operand(b, self.process)?;
        let cv = eval_operand(c, self.process)?;
        match self.bif_table.dispatch(*bif, &[av, bv, cv]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// bif2 {fail, bif, a, b, dst} -- non-GC form; identical dispatch.
    /// Opcode helper for [`Instruction::Bif2`] (extracted iter 42 Stage 2).
    fn op_bif2(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let av = eval_operand(a, self.process)?;
        let bv = eval_operand(b, self.process)?;
        // Iter 43: pdict BIFs need process access; the BifTable stubs
        // (which return `undefined` regardless of inputs) cannot mutate
        // the per-process dictionary. The CallExt / CallExtOnly arms
        // already route them through `self.process.pdict_*`; route the
        // Bif2 path the same way. The OTP bytecode emits `bif` ops for
        // these (see `bif.tab`: `bif erlang:put/2`), so proc_lib's
        // `init_p` setting `$ancestors` via `put('$ancestors', X)`
        // lands here, not in CallExt — pre-fix, the result was a
        // silent no-op and the badmatch in `init_ack/1` surfaced as
        // the kernel on_load child crash.
        if let Some(result) = self.try_pdict_bif_2(*bif, &av, &bv) {
            store_register(*dst, result, self.process)?;
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        match self.bif_table.dispatch(*bif, &[av, bv]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// bif1 {fail, bif, a, dst} -- non-GC 1-arg form.
    /// Opcode helper for [`Instruction::Bif1`] (extracted iter 42 Stage 2).
    fn op_bif1(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let av = eval_operand(a, self.process)?;
        // Iter 43: pdict BIFs need process access — see op_bif2 for the
        // full rationale. Route get/1, erase/1, get_keys/1 through the
        // process pdict instead of the BifTable stub.
        if let Some(result) = self.try_pdict_bif_1(*bif, &av) {
            store_register(*dst, result, self.process)?;
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        match self.bif_table.dispatch(*bif, &[av]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// bif3 {fail, bif, a, b, c, dst} -- non-GC 3-arg form.
    /// Opcode helper for [`Instruction::Bif3`]. Symmetric with `op_bif1`
    /// / `op_bif2`; no pdict short-circuit because no pdict BIF is 3-arg
    /// (`get/erase/put/get_keys` are 0/1/2-arg).
    #[allow(clippy::too_many_arguments)]
    fn op_bif3(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        c: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let av = eval_operand(a, self.process)?;
        let bv = eval_operand(b, self.process)?;
        let cv = eval_operand(c, self.process)?;
        match self.bif_table.dispatch(*bif, &[av, bv, cv]) {
            Ok(BifReturn::Term(result)) => {
                store_register(*dst, result, self.process)?;
                self.process.ip += 1;
            }
            Ok(BifReturn::Trap(future)) => {
                return Err(InterpError::Trapped {
                    resume_ip: self.process.ip + 1,
                    future: DebugFuture(future),
                });
            }
            Ok(BifReturn::ApplyFunCall { cont }) => {
                return Err(InterpError::ApplyFunRequested {
                    closure_entry_ip: self.process.ip,
                    resume_ip: self.process.ip + 1,
                    cont: Box::new(cont),
                });
            }
            Err(_) if *fail != Label::NO_FAIL => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Err(exc) => {
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// Route a `Bif0` opcode dispatching the zero-arg pdict BIFs
    /// (`erlang:get/0`, `erlang:erase/0`, `erlang:get_keys/0`) through
    /// `self.process.pdict_*` instead of the BifTable stubs (which
    /// return `undefined` without observing or mutating per-process
    /// state). Returns `Some(result)` if the call was a pdict BIF and
    /// has been handled; `None` to fall through to the regular BIF
    /// table. Iter 43.
    fn try_pdict_bif_0(&mut self, mod_name: &str, fun_name: &str) -> Option<Term> {
        if mod_name != "erlang" {
            return None;
        }
        match fun_name {
            "get" => Some(self.process.pdict_to_list()),
            "erase" => Some(self.process.pdict_erase_all()),
            "get_keys" => Some(self.process.pdict_keys()),
            _ => None,
        }
    }

    /// Route a `Bif1` opcode dispatching the one-arg pdict BIFs
    /// (`erlang:get/1`, `erlang:erase/1`, `erlang:get_keys/1`) through
    /// `self.process.pdict_*`. See `try_pdict_bif_0` for context.
    /// Iter 43.
    fn try_pdict_bif_1(&mut self, bif: BifRef, arg: &Term) -> Option<Term> {
        let entry = self.bif_table.entry_view(bif)?;
        if entry.module != "erlang" {
            return None;
        }
        match entry.function {
            "get" => Some(self.process.pdict_get(arg)),
            "erase" => Some(self.process.pdict_erase(arg)),
            "get_keys" => Some(self.process.pdict_keys_for_value(arg)),
            _ => None,
        }
    }

    /// Route a `Bif2` opcode dispatching `erlang:put/2` through
    /// `self.process.pdict_put`. See `try_pdict_bif_0` for context.
    /// Iter 43.
    fn try_pdict_bif_2(&mut self, bif: BifRef, key: &Term, val: &Term) -> Option<Term> {
        let entry = self.bif_table.entry_view(bif)?;
        if entry.module != "erlang" || entry.function != "put" {
            return None;
        }
        Some(self.process.pdict_put(key.clone(), val.clone()))
    }

    /// Non-mutating "is this a pdict BIF?" check.
    ///
    /// Pdict BIFs (`erlang:get/{0,1}`, `put/2`, `erase/{0,1}`,
    /// `get_keys/{0,1}`) need `&mut Process` access that the BifTable
    /// stubs can't carry; the `op_bif{0,1,2}` paths route them through
    /// `self.process.pdict_*` via `try_pdict_bif_{0,1,2}`. This
    /// classifier exists to debug_assert that `op_gc_bif{1,2}` NEVER
    /// see one: OTP's `bif.tab` classifies no pdict op as `gcbif`, so
    /// the compiler should not emit `gc_bif{1,2}` for them; an
    /// assertion catches any future OTP bump or IR-lowering bug that
    /// silently misroutes a pdict call to the stub. Defensive.
    ///
    /// The predicate is a single `HashSet::contains` against the set
    /// pre-computed at `BifTable::new` time; no per-call string comparison.
    fn is_pdict_bif(&self, bif: BifRef) -> bool {
        self.bif_table.is_pdict_bif(bif)
    }

    /// Float-arithmetic family (v0.5 A3).
    ///
    /// BEAM evaluates float expressions in a separate float-register
    /// bank (`self.process.fr_regs`). `fconv` coerces a term into a float
    /// register; `fmove` boxes/unboxes between the bank and the X/Y
    /// files; `fadd`/`fsub`/`fmul`/`fdiv`/`fnegate` operate FR-to-FR.
    ///
    /// The FP-exception model is per-operation: each arithmetic op
    /// checks the result with `is_finite()` and raises `error:badarith`
    /// (NOT an IEEE inf/NaN) on overflow or division-by-zero. This
    /// matches OTP's inline `erts_isfinite` check in `FLOAT_OP`
    /// (`float_instrs.tab`). The deprecated `fclearerror`/`fcheckerror`
    /// bracket is not emitted by the OTP 24+ compiler, so DREAM does
    /// not implement it.
    /// ------------------------------------------------------------------
    ///
    /// fconv {src, dst} -- term (int/float) -> float register; badarith
    /// on a non-number. OTP: `float_instrs.tab` `fconv`.
    /// Opcode helper for [`Instruction::Fconv`] (extracted iter 42 Stage 2).
    fn op_fconv(
        &mut self,
        src: &Operand,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        match float_of_term(&v) {
            Some(d) => {
                write_freg(self.process, *dst, d);
                self.process.ip += 1;
            }
            None => {
                let exc = Exception::badarith_no_interner();
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// fmove (fload direction) -- float literal / float-holding register
    /// -> float register. No coercion or error check (the compiler only
    /// emits this for known-float operands). OTP: `float_instrs.tab`
    /// `fload`.
    /// Opcode helper for [`Instruction::FmoveToFReg`] (extracted iter 42 Stage 2).
    fn op_fmove_to_f_reg(
        &mut self,
        src: &Operand,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        match v.0 {
            Repr::Float(d) => {
                write_freg(self.process, *dst, d);
                self.process.ip += 1;
            }
            // A non-float here is a miscompile rather than a runtime
            // badarith, but degrade gracefully (resilience.md: a typed
            // error beats a wrong silent result on user bytecode).
            _ => {
                let exc = Exception::badarith_no_interner();
                return Err(InterpError::Exception(exc));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// fmove (fstore direction) -- float register -> X/Y register,
    /// boxing the double as a `Repr::Float` term. OTP: `float_instrs.tab`
    /// `fstore`.
    /// Opcode helper for [`Instruction::FmoveFromFReg`] (extracted iter 42 Stage 2).
    fn op_fmove_from_f_reg(
        &mut self,
        src: &FReg,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let d = read_freg(self.process, *src);
        store_register(*dst, Term(Repr::Float(d)), self.process)?;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// fadd / fsub / fmul / fdiv -- FR op FR -> FR, with the per-op
    /// finite check raising badarith. OTP: `float_instrs.tab`
    /// `i_fadd`/`i_fsub`/`i_fmul`/`i_fdiv` -> `FLOAT_OP`.
    /// Opcode helper for [`Instruction::Fadd`] (extracted iter 42 Stage 2).
    fn op_fadd(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) + read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fsub`] (extracted iter 42 Stage 2).
    fn op_fsub(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) - read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fmul`] (extracted iter 42 Stage 2).
    fn op_fmul(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) * read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// Opcode helper for [`Instruction::Fdiv`] (extracted iter 42 Stage 2).
    fn op_fdiv(
        &mut self,
        a: &FReg,
        b: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = read_freg(self.process, *a) / read_freg(self.process, *b);
        self.float_op_result(*dst, r)
    }

    /// fnegate -- FR -> FR. OTP does no finite check (negating a finite
    /// float is always finite); DREAM matches.
    /// OTP: `float_instrs.tab` `i_fnegate`.
    /// Opcode helper for [`Instruction::Fnegate`] (extracted iter 42 Stage 2).
    fn op_fnegate(
        &mut self,
        src: &FReg,
        dst: &FReg,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let r = -read_freg(self.process, *src);
        write_freg(self.process, *dst, r);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// bif0 {dest, dst} -- inline 0-arity BIF (no fail label).
    ///
    /// Used for BIFs like erlang:self/0 that have no arguments and
    /// never fail. Dispatches against BifTable then ProcessBifTable
    /// (same fallback chain as CallExt). The result goes into `dst`;
    /// no call-stack manipulation because this is an inline BIF, not
    /// a function call.
    /// Opcode helper for [`Instruction::Bif0`] (extracted iter 42 Stage 2).
    fn op_bif0(
        &mut self,
        dest: &ExtFunc,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let module_name = dest.module.atom().as_str();
        let func_name = dest.function.atom().as_str();
        // Iter 43: route the zero-arg pdict BIFs through the process
        // pdict (see op_bif2 for the full rationale).
        if let Some(result) = self.try_pdict_bif_0(module_name, func_name) {
            store_register(*dst, result, self.process)?;
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        // Try pure BIF table first.
        if let Some(bif_ref) = self.bif_table.lookup(module_name, func_name, 0) {
            match self
                .bif_table
                .dispatch(bif_ref, &[])
                .map_err(InterpError::Exception)?
            {
                BifReturn::Term(result) => {
                    store_register(*dst, result, self.process)?;
                    self.process.ip += 1;
                }
                BifReturn::Trap(future) => {
                    return Err(InterpError::Trapped {
                        resume_ip: self.process.ip + 1,
                        future: DebugFuture(future),
                    });
                }
                BifReturn::ApplyFunCall { cont } => {
                    return Err(InterpError::ApplyFunRequested {
                        closure_entry_ip: self.process.ip,
                        resume_ip: self.process.ip + 1,
                        cont: Box::new(cont),
                    });
                }
            }
        } else if let Some(ctx) = self.proc_ctx.as_mut() {
            // Process-aware BIF fallback (e.g. erlang:self/0).
            if let Some(idx) = ctx.process_bif_table.lookup(module_name, func_name, 0) {
                match ctx
                    .process_bif_table
                    .dispatch(idx, &self.process.pid, &[], ctx.table)
                    .map_err(InterpError::Exception)?
                {
                    BifReturn::Term(result) => {
                        store_register(*dst, result, self.process)?;
                        self.process.ip += 1;
                    }
                    BifReturn::Trap(future) => {
                        return Err(InterpError::Trapped {
                            resume_ip: self.process.ip + 1,
                            future: DebugFuture(future),
                        });
                    }
                    BifReturn::ApplyFunCall { cont } => {
                        return Err(InterpError::ApplyFunRequested {
                            closure_entry_ip: self.process.ip,
                            resume_ip: self.process.ip + 1,
                            cont: Box::new(cont),
                        });
                    }
                }
            } else {
                return Err(InterpError::UnsupportedInstruction {
                    opcode: 9,
                    name: "bif0",
                });
            }
        } else {
            return Err(InterpError::UnsupportedInstruction {
                opcode: 9,
                name: "bif0",
            });
        }
        Ok(DispatchStep::Continue)
    }

    /// select_val {src, fail, cases}
    /// Opcode helper for [`Instruction::SelectVal`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_select_val(
        &mut self,
        src: &Operand,
        fail: &Label,
        cases: &Vec<(Term, Label)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let target = cases
            .iter()
            .find(|(case_val, _)| *case_val == v)
            .map(|(_, label)| *label)
            .unwrap_or(*fail);
        self.process.ip = resolve_label(&self.cur_module, target)?;
        Ok(DispatchStep::Continue)
    }

    /// put_list {head, tail, dst} -- build [head | tail]
    /// Opcode helper for [`Instruction::PutList`] (extracted iter 42 Stage 2).
    fn op_put_list(
        &mut self,
        head: &Operand,
        tail: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::put_list(self.process, head, tail, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// put_tuple {dst, elements} -- build a tuple
    /// Opcode helper for [`Instruction::PutTuple`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_put_tuple(
        &mut self,
        dst: &Register,
        elements: &Vec<Operand>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::put_tuple(self.process, *dst, elements)?;
        Ok(DispatchStep::Continue)
    }

    /// get_tuple_element {src, index, dst}
    /// Opcode helper for [`Instruction::GetTupleElement`] (extracted iter 42 Stage 2).
    fn op_get_tuple_element(
        &mut self,
        src: &Operand,
        index: &u32,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::get_tuple_element(self.process, src, *index, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// is_tagged_tuple {fail, src, arity, tag}
    /// Opcode helper for [`Instruction::IsTaggedTuple`] (extracted iter 42 Stage 2).
    fn op_is_tagged_tuple(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &u32,
        tag: &AtomIndex,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_tagged_tuple(self.process, &self.cur_module, *fail, src, *arity, tag)?;
        Ok(DispatchStep::Continue)
    }

    /// is_pid {fail, src}
    /// Opcode helper for [`Instruction::IsPid`] (extracted iter 42 Stage 2).
    fn op_is_pid(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_pid(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_list {fail, src}
    /// Opcode helper for [`Instruction::IsList`] (extracted iter 42 Stage 2).
    fn op_is_list(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_list(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_nil {fail, src}
    /// Opcode helper for [`Instruction::IsNil`] (extracted iter 42 Stage 2).
    fn op_is_nil(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_nil(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_any_native_record {fail, src} -- OTP-29 native-record type test.
    ///
    /// DREAM has no native records; this always branches to `fail`. Evaluating
    /// `src` is required for side-effect-free consistency (no exception, just
    /// a guard branch).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `is_any_native_record`,
    /// opcode 186. See [`dreamvm_ir::Instruction::IsAnyNativeRecord`].
    fn op_is_any_native_record(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Evaluate src so any register-read errors surface faithfully.
        let _ = eval_operand(src, self.process)?;
        // DREAM has no native records: always branch to fail.
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// is_native_record {fail, rec, module, name} -- OTP-29 named native-record
    /// type-test guard (opcode 187).
    ///
    /// DREAM has no native-record representation; this always branches to
    /// `fail`. The `module` and `name` operands are dropped; `rec` is evaluated
    /// so any register-read errors surface faithfully.
    ///
    /// OTP source: `lib/compiler/src/genop.tab` opcode 187.
    /// See [`dreamvm_ir::Instruction::IsNativeRecord`].
    fn op_is_native_record(
        &mut self,
        fail: &Label,
        rec: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let _ = eval_operand(rec, self.process)?;
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// get_record_elements {fail, rec, elements} -- OTP-29 native-record field
    /// extraction (opcode 188).
    ///
    /// DREAM has no native-record representation; this always branches to
    /// `fail`. In well-compiled OTP-29 code this is only reachable past a
    /// successful `is_native_record` guard, which DREAM never passes.
    ///
    /// OTP source: `lib/compiler/src/genop.tab` opcode 188.
    /// See [`dreamvm_ir::Instruction::GetRecordElements`].
    fn op_get_record_elements(
        &mut self,
        fail: &Label,
        rec: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let _ = eval_operand(rec, self.process)?;
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// is_record_accessible {fail, rec, scope} -- OTP-29 native-record
    /// visibility guard (opcode 190).
    ///
    /// DREAM has no native-record representation; this always branches to
    /// `fail`. The `scope` operand is dropped.
    ///
    /// OTP source: `lib/compiler/src/genop.tab` opcode 190.
    /// See [`dreamvm_ir::Instruction::IsRecordAccessible`].
    fn op_is_record_accessible(
        &mut self,
        fail: &Label,
        rec: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let _ = eval_operand(rec, self.process)?;
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// get_record_field {fail, rec, id, field, dst} -- OTP-29 single-field
    /// native-record read (opcode 191).
    ///
    /// DREAM has no native-record representation; this always branches to
    /// `fail`. The `id`, `field`, and `dst` operands are not used.
    ///
    /// OTP source: `lib/compiler/src/genop.tab` opcode 191.
    /// See [`dreamvm_ir::Instruction::GetRecordField`].
    fn op_get_record_field(
        &mut self,
        fail: &Label,
        rec: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let _ = eval_operand(rec, self.process)?;
        if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        self.process.ip = resolve_label(&self.cur_module, *fail)?;
        Ok(DispatchStep::Continue)
    }

    /// swap {a, b} -- swap two registers
    /// Opcode helper for [`Instruction::Swap`] (extracted iter 42 Stage 2).
    fn op_swap(
        &mut self,
        a: &Register,
        b: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::swap(self.process, *a, *b)?;
        Ok(DispatchStep::Continue)
    }

    /// test_heap {heap_need, live} -- no-op at v0.2
    /// Opcode helper for [`Instruction::TestHeap`] (extracted iter 42 Stage 2).
    fn op_test_heap(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Stop-the-world GC; no pre-allocation needed.
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// init_yregs {regs} -- zero the listed Y-register slots
    /// Opcode helper for [`Instruction::InitYregs`] (extracted iter 42 Stage 2).
    fn op_init_yregs(
        &mut self,
        regs: &Vec<u16>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_top = self.process.y_top;
        for &idx in regs {
            let idx = idx as usize;
            if idx < y_top {
                self.process.y_stack[y_top - 1 - idx] = dreamvm_term::Term(Repr::Nil);
            }
            // Out-of-range: ignore; the slot was never allocated.
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// send -- send X[1] to X[0]; requires ProcessBifCtx.
    ///
    /// X[0] = target Pid, X[1] = message.
    /// Returns the message in X[0] per BEAM semantics.
    /// Opcode helper for [`Instruction::Send`] (extracted iter 42 Stage 2).
    fn op_send(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let to_term = self.process.x_regs[0].clone();
        let msg_term = self.process.x_regs[1].clone();

        // Chain B: emit send trace event BEFORE delivery per OTP semantics.
        // OTP: `trace_send` fires before `ERL_MESSAGE_SEND` in `do_send`
        // (bif.c). The trace event arrives in the tracer's mailbox BEFORE
        // the payload so a tracer parked in receive sees the trace first.
        if self.process.trace_flags != 0
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
        {
            use dreamvm_bif_erlang::trace::{emit_send_event, process_trace_pair};
            use dreamvm_process::trace_flags::TRACE_SEND;

            let cur_pid = self.process.pid.inner().clone();
            let (tf, tracer) = process_trace_pair(ctx.table, &cur_pid);
            if tf & TRACE_SEND != 0
                && let Some(tracer_pid) = tracer
            {
                emit_send_event(
                    ctx.table,
                    &cur_pid,
                    &tracer_pid,
                    msg_term.clone(),
                    to_term.clone(),
                );
            }
        }

        if let Some(ctx) = self.proc_ctx.as_mut() {
            // OTP's `Dest ! Msg` and `erlang:send/2` share `do_send`
            // (bif.c). For a bare atom target with no registered process
            // or port, `do_send` returns `SEND_BADARG` (bif.c:2526) --
            // sending to an unregistered local name is a badarg, NOT a
            // silent drop. The shared resolver in `dreamvm-process`
            // returns `Ok(None)` for the unregistered case; we have to
            // distinguish that here and raise badarg only when the
            // target was a bare atom with no live registration.
            //
            // For Pid / Tuple / Ref shapes, missing-target is BEAM's
            // silent drop (the inner pid / alias / remote peer is just
            // gone); we propagate that as a no-op.
            let caller = self.process.pid.clone();
            let target_was_atom = matches!(&to_term.0, Repr::Atom(_));
            let delivered = ctx
                .table
                .deliver_send(caller.inner(), &to_term, msg_term.clone(), false)
                .map_err(|_| {
                    InterpError::Exception(dreamvm_error::Exception::badarg_no_interner())
                })?;
            match delivered {
                Some(target_pid) => {
                    // Local hit: mirror the wake on ctx.wakeups so the
                    // scheduler unparks a Waiting receive at slot end
                    // (the `op_send` site uses ctx.wakeups; the BIF site
                    // uses pending_wakeups -- two drains, same shape).
                    ctx.wakeups.push(target_pid);
                }
                None => {
                    // Remote enqueue, dead-pid drop, alias-not-found,
                    // unregistered atom name -- all silent except the
                    // bare-atom case (BEAM raises badarg there).
                    if target_was_atom {
                        return Err(InterpError::Exception(
                            dreamvm_error::Exception::badarg_no_interner(),
                        ));
                    }
                }
            }
        } else {
            // No self.process context: only Pid sends are supported.
            match &to_term.0 {
                Repr::Pid(_) => {}
                _ => {
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badarg_no_interner(),
                    ));
                }
            }
        }
        // Return the message per BEAM send/! semantics.
        self.process.x_regs[0] = msg_term;
        // `send` is a plain expression-yielding opcode (the result of
        // `Dest ! Msg` is `Msg`); no call frame was pushed.
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// loop_rec {fail, dst} -- peek at the mailbox head
    ///
    /// Signal drain (E2): before each LoopRec scan, drain the self.process's
    /// signal queue. Signals checked preemptively here -- Exit signals
    /// may kill the self.process (returning immediately), while Down/Monitor/
    /// Link/Unlink signals update self.process state or deliver mailbox
    /// messages.
    ///
    /// OTP: the middle-queue drain (`erts_proc_sig_receive_helper` in
    /// `erl_proc_sig_queue.c:7716`, called from `msg_instrs.tab:88`)
    /// is invoked when the mailbox is empty at the `loop_rec__` entry
    /// point. DREAM mirrors this by draining before each `LoopRec`
    /// dispatch.
    ///
    /// If the self.process has a message (after signal drain), put it in `dst`
    /// and fall through. If no message, jump to `fail` (which should
    /// reach a `wait`).
    ///
    /// Requires ProcessBifCtx to access the self.process's mailbox and signal
    /// queue via the ProcessTable. If self.proc_ctx is None (single-self.process
    /// mode without a scheduler), jump to fail unconditionally.
    /// Opcode helper for [`Instruction::LoopRec`] (extracted iter 42 Stage 2).
    fn op_loop_rec(
        &mut self,
        fail: &Label,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // ---- Signal drain ----
        //
        // Before scanning the mailbox, drain the signal queue (Exit may
        // kill the self.process; Down/Monitor/Link/Unlink update state or
        // deliver a mailbox message). Shared with the reduction-boundary
        // drain (A.15) via `drain_signals`. A kill propagates as an
        // `Err(Exception)` here, bypassing any catch/try frames -- an
        // exit-signal termination is not a catchable in-code exception.
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();
            drain_signals(ctx, &caller_erl_pid)?;
        }

        let has_msg = if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();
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
            let msg = if let Some(ctx) = self.proc_ctx.as_mut() {
                let caller_erl_pid = self.process.pid.inner().clone();
                ctx.table
                    .get_mut(&caller_erl_pid)
                    .and_then(|p| p.mailbox.peek_current().cloned())
                    .unwrap_or(dreamvm_term::Term(Repr::Nil))
            } else {
                dreamvm_term::Term(Repr::Nil)
            };
            store_register(*dst, msg, self.process)?;
            self.process.ip += 1;
        } else if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        } else {
            self.process.ip = resolve_label(&self.cur_module, *fail)?;
        }
        Ok(DispatchStep::Continue)
    }

    /// loop_rec_end {start} -- advance mailbox past current; retry
    /// Opcode helper for [`Instruction::LoopRecEnd`] (extracted iter 42 Stage 2).
    fn op_loop_rec_end(
        &mut self,
        start: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();
            if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                proc.mailbox.advance_save();
            }
        }
        // Charge 1 reduction per scanned non-matching message.
        //
        // OTP reference: `erts/emulator/beam/emu/msg_instrs.tab::loop_rec_end`
        // -- `FCALLS--` immediately before the jump back to `loop_rec__`. This
        // makes selective receive against a large mailbox subject to the normal
        // scheduler yield check (fcalls <= 0), maintaining fairness. Without
        // this charge a process scanning N non-matching messages runs for N
        // iterations without ever yielding.
        self.process.charge_reductions(1);
        self.process.ip = resolve_label(&self.cur_module, *start)?;
        Ok(DispatchStep::Continue)
    }

    /// remove_message -- remove the current message from the mailbox
    /// Opcode helper for [`Instruction::RemoveMessage`] (extracted iter 42 Stage 2).
    fn op_remove_message(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();

            // Chain B: emit receive trace event BEFORE consuming the message.
            // OTP: `trace_receive` / `trace_receive_session` in erl_trace.c:854.
            //
            // The matched message is in X[0]: `LoopRec` stored it there when
            // the pattern succeeded.  Reading X[0] is cheaper than re-peeking
            // the mailbox and does not require a second table lookup.
            if self.process.trace_flags != 0 {
                use dreamvm_bif_erlang::trace::{emit_recv_event, process_trace_pair};
                use dreamvm_process::trace_flags::TRACE_RECEIVE;

                let (tf, tracer) = process_trace_pair(ctx.table, &caller_erl_pid);
                if tf & TRACE_RECEIVE != 0
                    && let Some(tracer_pid) = tracer
                {
                    // X[0] holds the matched message (set by LoopRec at match
                    // time; untouched until RemoveMessage fires).
                    let msg = self.process.x_regs[0].clone();
                    emit_recv_event(ctx.table, &caller_erl_pid, &tracer_pid, msg);
                }
            }

            if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                proc.mailbox.consume_current();
                // Seq_trace token propagation: pop the token slot that was
                // attached to the consumed message and, if non-None, install it
                // on this process.
                //
                // OTP `emu/msg_instrs.tab:179`:
                //   `SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp);`
                // followed by `seq_trace_clock` / `seq_trace_lastcnt` update
                // (lines 195-198). DREAM mirrors this via
                // `Process::apply_inbound_seq_trace_token`.
                let inbound_token = proc.pop_mailbox_token();
                if let Some(token) = inbound_token {
                    proc.apply_inbound_seq_trace_token(token);
                }
            }
            // The receive matched a message: cancel any armed
            // `after`-timer so a later sweep does not resume this
            // self.process a second time. OTP: `erts_cancel_proc_timer`
            // on receive completion (`emu/msg_instrs.tab`).
            ctx.table.cancel_receive_timer(&caller_erl_pid);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// wait {start} -- block until a message arrives
    ///
    /// Returns WaitingForMessage so the scheduler can park the self.process.
    /// The `start` label is the LoopRec instruction to resume at.
    /// Opcode helper for [`Instruction::Wait`] (extracted iter 42 Stage 2).
    fn op_wait(
        &mut self,
        start: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let resume_ip = resolve_label(&self.cur_module, *start)?;
        // Save self.cur_module so the self.process resumes in the correct module
        // if it was parked inside a cross-module callee.
        self.process.dispatch_module = Some(Arc::clone(&self.cur_module));
        Ok(DispatchStep::Wait { resume_ip })
    }

    /// ==================================================================
    /// v0.4 A1a opcodes
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// jump {label} -- unconditional branch to label.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab jump/1.
    /// Semantics: goto $Fail (i.e. branch to label unconditionally).
    /// Opcode helper for [`Instruction::Jump`] (extracted iter 42 Stage 2).
    fn op_jump(
        &mut self,
        label: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip = resolve_label(&self.cur_module, *label)?;
        Ok(DispatchStep::Continue)
    }

    /// case_end {src} -- raise error:{case_clause, Src}.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab case_end/1.
    /// Semantics: c_p->fvalue = Src; c_p->freason = EXC_CASE_CLAUSE;
    ///            goto find_func_info;
    /// Opcode helper for [`Instruction::CaseEnd`] (extracted iter 42 Stage 2).
    fn op_case_end(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let exc = dreamvm_error::Exception::case_clause_no_interner(v);
        Err(InterpError::Exception(exc))
    }

    /// get_hd {src, dst} -- extract the head of a cons cell.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_hd/2.
    /// Semantics: $Hd = CAR(list_val($Src));
    ///
    /// The compiler usually guards with is_nonempty_list before get_hd.
    /// DREAM raises badmatch defensively if src is not a cons.
    /// Opcode helper for [`Instruction::GetHd`] (extracted iter 42 Stage 2).
    fn op_get_hd(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::get_hd(self.process, src, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// get_tl {src, dst} -- extract the tail of a cons cell.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_tl/2.
    /// Semantics: $Tl = CDR(list_val($Src));
    /// Opcode helper for [`Instruction::GetTl`] (extracted iter 42 Stage 2).
    fn op_get_tl(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::get_tl(self.process, src, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// get_list {src, hd, tl} -- split cons into head and tail.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_list/3.
    /// Semantics: $Hd = CAR(list_val($Src)); $Tl = CDR(list_val($Src));
    /// Opcode helper for [`Instruction::GetList`] (extracted iter 42 Stage 2).
    fn op_get_list(
        &mut self,
        src: &Operand,
        hd: &Register,
        tl: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::data::get_list(self.process, src, *hd, *tl)?;
        Ok(DispatchStep::Continue)
    }

    /// get_map_elements {fail, src, pairs} -- destructure a map by keys.
    ///
    /// For each (key, dst) pair: look up key in src map. If any key is
    /// absent, branch to fail. If fail == NO_FAIL, raise badmatch.
    ///
    /// OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
    /// emit_i_get_map_elements (line 422): binary-search key lookup.
    /// Opcode helper for [`Instruction::GetMapElements`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_get_map_elements(
        &mut self,
        fail: &Label,
        src: &Operand,
        pairs: &Vec<(Operand, Register)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::maps::get_map_elements(self.process, &self.cur_module, *fail, src, pairs)?;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::HasMapFields`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_has_map_fields(
        &mut self,
        fail: &Label,
        src: &Operand,
        keys: &Vec<Operand>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::maps::has_map_fields(self.process, &self.cur_module, *fail, src, keys)?;
        Ok(DispatchStep::Continue)
    }

    /// put_map_assoc {fail, src, dst, pairs} -- insert/update map keys.
    ///
    /// Builds a new sorted-Vec map from src with each (key, val) pair
    /// merged in (insert if absent, overwrite if present).
    ///
    /// OTP source: erts/emulator/beam/emu/ops.tab put_map_assoc ->
    /// i_put_map_assoc; erts_maps_put in erl_map.c.
    /// Opcode helper for [`Instruction::PutMapAssoc`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_put_map_assoc(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        pairs: &Vec<(Operand, Operand)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::maps::put_map_assoc(self.process, &self.cur_module, *fail, src, *dst, pairs)?;
        Ok(DispatchStep::Continue)
    }

    /// put_map_exact {fail, src, dst, pairs} -- update existing keys only.
    ///
    /// Like put_map_assoc but each key must already exist in src. If any
    /// key is absent, branch to fail (or raise badkey if NO_FAIL).
    ///
    /// OTP source: erts/emulator/beam/emu/ops.tab put_map_exact ->
    /// sorted_put_map_exact; erts_maps_update in erl_map.c.
    /// Opcode helper for [`Instruction::PutMapExact`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_put_map_exact(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        pairs: &Vec<(Operand, Operand)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::maps::put_map_exact(self.process, &self.cur_module, *fail, src, *dst, pairs)?;
        Ok(DispatchStep::Continue)
    }

    /// is_map {fail, src} -- type-test guard.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_map/2.
    /// Opcode helper for [`Instruction::IsMap`] (extracted iter 42 Stage 2).
    fn op_is_map(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_map(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_tuple {fail, src} -- type-test guard.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_tuple/2.
    /// Opcode helper for [`Instruction::IsTuple`] (extracted iter 42 Stage 2).
    fn op_is_tuple(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_tuple(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// select_tuple_arity {src, fail, cases} -- dispatch on tuple arity.
    ///
    /// Reads the arity (element count) of the tuple in src and jumps to
    /// the matching label. Falls through to fail if no arity matches.
    ///
    /// OTP source: erts/emulator/beam/emu/select_instrs.tab
    /// i_select_tuple_arity / i_select_tuple_arity2.
    /// Opcode helper for [`Instruction::SelectTupleArity`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_select_tuple_arity(
        &mut self,
        src: &Operand,
        fail: &Label,
        cases: &Vec<(u32, Label)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let arity = match &v.0 {
            Repr::Tuple(elems) => elems.len() as u32,
            _ => {
                // Not a tuple: branch to fail (compiler always guards with
                // is_tuple first; reaching here indicates a logic bug).
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
                return Ok(DispatchStep::Continue);
            }
        };
        let target = cases
            .iter()
            .find(|(a, _)| *a == arity)
            .map(|(_, lbl)| *lbl)
            .unwrap_or(*fail);
        self.process.ip = resolve_label(&self.cur_module, target)?;
        Ok(DispatchStep::Continue)
    }

    /// trim {words, remaining} -- shrink Y-register frame by `words` slots.
    ///
    /// Discards the bottom `words` Y-register slots. In BEAM's physical
    /// stack the oldest Y-registers sit at the bottom; in DREAM's
    /// Vec<Term> model the oldest slot is index 0 (slot Y[0] maps to
    /// y_stack[stack_len - 1]). Trimming removes the `words` slots that
    /// are now dead (the lowest-indexed live slots), equivalent to
    /// advancing E by `words` words.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_trim/1.
    /// Semantics: E += Words; E[0] = NIL;
    /// Opcode helper for [`Instruction::Trim`] (extracted iter 42 Stage 2).
    fn op_trim(&mut self, words: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let words = *words as usize;
        // BEAM `trim N M`: advances E by N, removing Y(0)..Y(N-1) and
        // renumbering old Y(N)..Y(N+M-1) as the new Y(0)..Y(M-1).
        //
        // In DREAM's Vec layout Y(idx) = y_stack[y_top-1-idx]:
        //   Y(0) = y_stack[y_top-1]   (top-of-stack)
        //   Y(N-1) = y_stack[y_top-N]
        //
        // Decrementing y_top by N makes Y(0)..Y(N-1) inaccessible,
        // leaving old Y(N..) re-indexed as new Y(0..) as BEAM requires.
        // Do NOT truncate y_stack: latent data above y_top is preserved
        // so outer-catch frames can still see it.
        self.process.y_top = self.process.y_top.saturating_sub(words);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// update_record {size, src, dst, updates} -- copy-update tuple.
    ///
    /// Copies the tuple src (of `size` fields) and overwrites selected
    /// fields at 1-based offsets. The hint (copy/reuse) is ignored at
    /// v0.4; DREAM always produces a fresh copy.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_update_record_copy/5.
    /// Semantics: sys_memcpy(HTOP, tuple_val(Src), size+1); HTOP[offset] = Element;
    ///            Dst = make_tuple(HTOP); HTOP += size+1;
    /// Opcode helper for [`Instruction::UpdateRecord`] (extracted iter 42 Stage 2).
    fn op_update_record(
        &mut self,
        size: &u32,
        src: &Operand,
        dst: &Register,
        updates: &Vec<(u32, Operand)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let src_val = eval_operand(src, self.process)?;
        let new_tuple = match &src_val.0 {
            Repr::Tuple(elems) => {
                if elems.len() != *size as usize {
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badarg_no_interner(),
                    ));
                }
                let mut new_elems = elems.clone();
                for (offset, val_op) in updates {
                    let val = eval_operand(val_op, self.process)?;
                    // offset is 1-based (BEAM tuple field index).
                    let idx = (*offset as usize).saturating_sub(1);
                    if idx < new_elems.len() {
                        new_elems[idx] = val;
                    } else {
                        return Err(InterpError::Exception(
                            dreamvm_error::Exception::badarg_no_interner(),
                        ));
                    }
                }
                Term(Repr::Tuple(new_elems))
            }
            _ => {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            }
        };
        store_register(*dst, new_tuple, self.process)?;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// wait_timeout {start, timeout} -- block until message or timeout.
    ///
    /// Mirrors OTP `wait.src`/`wait.int` + `wait.execute`
    /// (`emu/msg_instrs.tab:317-385`):
    ///   - a message is already present  -> jump to `start` (LoopRec) and
    ///     retry the match (no parking);
    ///   - timeout `infinity`            -> set F_TIMO, park forever (same
    ///     as `wait`): WaitingForMessage;
    ///   - timeout `0`                   -> fall through immediately to the
    ///     `timeout` opcode (`$NEXT0()`), running the `after` clause now;
    ///   - timeout `N > 0`               -> arm a receive-after timer and
    ///     park: WaitingForTimeout. The scheduler resumes at `start` on a
    ///     message or at the `timeout` opcode (ip+1) on expiry;
    ///   - any other value (negative, non-integer, too large) ->
    ///     error:timeout_value (EXC_TIMEOUT_VALUE).
    ///
    /// The interpreter does not read the clock (it has no `dreamvm-timer`
    /// dep); it returns the *relative* timeout and lets the scheduler --
    /// which already calls `now_ms()` each slot -- compute the absolute
    /// deadline. The `timeout` opcode sits at ip+1 (the compiler always
    /// emits it immediately after `wait_timeout`).
    /// Opcode helper for [`Instruction::WaitTimeout`] (extracted iter 42 Stage 2).
    fn op_wait_timeout(
        &mut self,
        start: &Label,
        timeout: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let has_msg = if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();
            ctx.table
                .get_mut(&caller_erl_pid)
                .map(|p| p.mailbox.peek_current().is_some())
                .unwrap_or(false)
        } else {
            false
        };

        if has_msg {
            // A message is waiting: retry the receive match at LoopRec.
            self.process.ip = resolve_label(&self.cur_module, *start)?;
        } else {
            // Classify the timeout operand.
            let timeout_val = eval_operand(timeout, self.process)?;
            let timeout_ms: Option<u64> = match &timeout_val.0 {
                Repr::Atom(a) if a.atom().as_str() == "infinity" => None,
                Repr::Int(n) if *n >= 0 => Some(*n as u64),
                // Negative, non-integer, or bigint (always out of the
                // 0..=ERTS_MAX_PROCESS_TIMER ms range) timeout values are
                // EXC_TIMEOUT_VALUE in OTP. The save pointer is reset to
                // the first message before raising (`wait.src`).
                _ => {
                    if let Some(ctx) = self.proc_ctx.as_mut() {
                        let caller_erl_pid = self.process.pid.inner().clone();
                        if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                            proc.mailbox.reset_save();
                        }
                    }
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::timeout_value_no_interner(),
                    ));
                }
            };

            let resume_ip = resolve_label(&self.cur_module, *start)?;
            // Save self.cur_module for cross-module resume correctness on both
            // the message-arrival and timer-fire wakeup paths.
            self.process.dispatch_module = Some(Arc::clone(&self.cur_module));

            match timeout_ms {
                // infinity: park forever, no timer (identical to `wait`).
                None => return Ok(DispatchStep::Wait { resume_ip }),
                // Zero: do not park; run the `after` clause immediately by
                // falling through to the `timeout` opcode at ip+1.
                Some(0) => {
                    self.process.ip += 1;
                }
                // Positive: arm a receive-after timer and park -- but only
                // if one is not already armed. A self.process woken by a
                // non-matching message re-enters `wait_timeout`; OTP
                // guards re-arming with `(c_p->flags & (F_INSLPQUEUE |
                // F_TIMO)) == 0` (`wait.src`) so the ORIGINAL deadline is
                // preserved. DREAM mirrors this: if `receive_timer` is
                // already set, park via `WaitingForMessage` (no re-arm).
                Some(ms) => {
                    let already_armed = self
                        .proc_ctx
                        .as_mut()
                        .and_then(|ctx| ctx.table.get(self.process.pid.inner()))
                        .map(|p| p.receive_timer.is_some())
                        .unwrap_or(false);
                    if already_armed {
                        return Ok(DispatchStep::Wait { resume_ip });
                    }
                    return Ok(DispatchStep::WaitTimeout {
                        resume_ip,
                        timeout_ip: self.process.ip + 1,
                        timeout_ms: ms,
                    });
                }
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// timeout -- receive-timeout expiry marker.
    ///
    /// Resets the mailbox save pointer to the head so the next receive
    /// rescans the whole queue. The scheduler's timer delivery is
    /// responsible for resuming at the instruction *after* the
    /// wait_timeout block, which is where `timeout` sits.
    ///
    /// OTP source: erts/emulator/beam/emu/msg_instrs.tab timeout/0 --
    /// `timeout()` calls `erts_msgq_set_save_first(c_p)` ("Reset the
    /// save pointer so that the next receive statement will examine the
    /// first message first").
    /// Opcode helper for [`Instruction::Timeout`] (extracted iter 42 Stage 2).
    fn op_timeout(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = self.process.pid.inner().clone();
            if let Some(proc) = ctx.table.get_mut(&caller_erl_pid) {
                proc.mailbox.reset_save();
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// ==================================================================
    /// v0.4 A1b opcodes
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// is_nonempty_list {fail, src} -- type-test guard for cons cells.
    ///
    /// Branches to `fail` if src is not a cons cell. Unlike `is_list`
    /// (which accepts nil), this rejects nil and accepts only Cons.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab is_nonempty_list/2.
    /// Semantics: if (is_not_list($Src)) { $FAIL($Fail); }
    /// (`is_not_list` tests the list tag, rejecting nil.)
    /// Opcode helper for [`Instruction::IsNonemptyList`] (extracted iter 42 Stage 2).
    fn op_is_nonempty_list(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_nonempty_list(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// badrecord {src} -- raise error:{badrecord, Src}.
    ///
    /// Emitted after a failed is_tagged_tuple guard when the value was
    /// a tuple but not the expected record shape.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab badrecord/1.
    /// Semantics: c_p->fvalue = $Src; c_p->freason = EXC_BADRECORD;
    ///            goto find_func_info;
    /// Opcode helper for [`Instruction::BadRecord`] (extracted iter 42 Stage 2).
    fn op_bad_record(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let exc = dreamvm_error::Exception::badrecord_no_interner(v);
        Err(InterpError::Exception(exc))
    }

    /// catch {y, fail} -- push a catch frame.
    ///
    /// Pushes a CatchFrame onto self.process.catch_stack. The handler label
    /// `fail` is also stored in Y[y] (as a u32 integer literal) matching
    /// OTP's c_p->catches++ and Y = Fail semantics.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab catch/2.
    /// Semantics: c_p->catches++; $Y = $Fail;
    /// Opcode helper for [`Instruction::Catch`] (extracted iter 42 Stage 2).
    fn op_catch(
        &mut self,
        y: &u16,
        fail: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_idx = *y as usize;
        let stack_depth = self.process.call_stack.len() as u32;
        // Record y_top (the watermark), not y_stack.len(), so raise_exception
        // restores the logical depth rather than the physical buffer length.
        let y_stack_depth = self.process.y_top as u32;
        self.process.catch_stack.push(dreamvm_error::CatchFrame {
            label: fail.0,
            stack_depth,
            y_stack_depth,
            heap_top: 0, // GC heap tracking deferred to dreamvm-gc.
        });
        // Record the current module so cross-module unwinding resolves
        // the handler label in the correct module (G1b).
        self.process
            .module_catch_stack
            .push(Arc::clone(&self.cur_module));
        // Store the label number in Y[y] as a sentinel (matches OTP's
        // "Y = Fail" which stores the handler address in the stack slot).
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = dreamvm_term::Term::from(fail.0 as i64);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// catch_end {y} -- pop the catch frame; handle exception if present.
    ///
    /// If X[0] is NON_VALUE (exception unwound to this handler):
    ///   - throw class: X[0] = X[1] (the thrown value)
    ///   - error class: X[0] = {'EXIT', {X[1], X[2]}} (reason + stacktrace)
    ///   - exit  class: X[0] = {'EXIT', X[1]} (bare reason)
    ///
    /// If X[0] is a normal value (no exception), just pop the frame.
    ///
    /// OTP source: erts/emulator/beam/jit/x86/instr_common.cpp
    /// `emit_catch_end_shared`: throw -> x0 = x1; error ->
    /// ARG2 = add_stacktrace(c_p, x1, x2), then fall through to
    /// build TUPLE2(am_EXIT, ARG2); exit -> skip add_stacktrace so
    /// ARG2 = x1, build TUPLE2(am_EXIT, x1). `add_stacktrace`
    /// (beam_common.c:730) = TUPLE2(Value, Where) = {Reason, Stack}.
    /// X[2] already holds the symbolic stacktrace, set by
    /// raise_exception (mirrors reg[2] = c_p->ftrace, beam_common.c:543).
    /// Opcode helper for [`Instruction::CatchEnd`] (extracted iter 42 Stage 2).
    fn op_catch_end(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Pop both the catch frame and its module snapshot.
        self.process.catch_stack.pop();
        self.process.module_catch_stack.pop();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = Term(Repr::Nil);
        }
        // Check if we are on the exception path (X[0] == NON_VALUE).
        if self.process.x_regs[0].is_non_value() {
            // X[3] holds the exception class atom.
            let class_atom = self.process.x_regs[3].clone();
            let is_throw = match &class_atom.0 {
                Repr::Atom(idx) => idx.atom().as_str() == "throw",
                _ => false,
            };
            let is_error = match &class_atom.0 {
                Repr::Atom(idx) => idx.atom().as_str() == "error",
                _ => false,
            };
            if is_throw {
                // throw: expose the thrown value directly.
                // OTP catch_end: x0 = x1.
                self.process.x_regs[0] = self.process.x_regs[1].clone();
            } else {
                // error or exit: wrap as {'EXIT', Inner}.
                // For the error class, Inner = {Reason, Stacktrace}
                // (add_stacktrace); for exit, Inner = Reason (bare).
                use std::sync::OnceLock;
                static EXIT_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
                let exit_atom = EXIT_ATOM
                    .get_or_init(|| {
                        erly_symbols::Atom::from_utf8(b"EXIT").expect("EXIT is a valid ASCII atom")
                    })
                    .clone();
                let reason = self.process.x_regs[1].clone();
                let inner = if is_error {
                    // {Reason, Stacktrace} -- X[2] holds the trace.
                    Term(Repr::Tuple(vec![reason, self.process.x_regs[2].clone()]))
                } else {
                    reason
                };
                self.process.x_regs[0] = Term(Repr::Tuple(vec![
                    dreamvm_term::Term::atom(exit_atom),
                    inner,
                ]));
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try {y, fail} -- push a try frame (same mechanism as catch).
    ///
    /// On exception, the dispatcher unwinds to this frame and sets up
    /// X[0..=3] with class/reason/stacktrace/class_atom before jumping
    /// to `fail`. The `try_case` handler then reads X[3] -> X[0].
    ///
    /// OTP source: `try` is the same instruction as `catch` at bytecode
    /// level in OTP -- same increment of c_p->catches, same Y storage.
    /// OTP source: erts/emulator/beam/emu/instrs.tab catch/2.
    /// Opcode helper for [`Instruction::Try`] (extracted iter 42 Stage 2).
    fn op_try(
        &mut self,
        y: &u16,
        fail: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_idx = *y as usize;
        let stack_depth = self.process.call_stack.len() as u32;
        // Record y_top (the watermark), not y_stack.len().
        let y_stack_depth = self.process.y_top as u32;
        self.process.catch_stack.push(dreamvm_error::CatchFrame {
            label: fail.0,
            stack_depth,
            y_stack_depth,
            heap_top: 0,
        });
        // Record the current module for cross-module unwind (G1b).
        self.process
            .module_catch_stack
            .push(Arc::clone(&self.cur_module));
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = dreamvm_term::Term::from(fail.0 as i64);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try_case {y} -- enter try exception handler; X[0] = X[3] (class).
    ///
    /// Pops the try frame. X[0] was NON_VALUE (set during unwinding);
    /// try_case moves the class atom from X[3] to X[0] so the handler
    /// body sees: X[0]=class, X[1]=reason, X[2]=stacktrace.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab try_case/1.
    /// Semantics: $try_end($Y); ASSERT(is_non_value(x(0))); x(0) = x(3);
    /// Opcode helper for [`Instruction::TryCase`] (extracted iter 42 Stage 2).
    fn op_try_case(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Pop both the try frame and its module snapshot.
        self.process.catch_stack.pop();
        self.process.module_catch_stack.pop();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = Term(Repr::Nil);
        }
        // Move class atom from X[3] to X[0].
        // OTP try_case: x(0) = x(3);
        self.process.x_regs[0] = self.process.x_regs[3].clone();
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try_end {y} -- pop the try frame on normal (no-exception) exit.
    ///
    /// Decrements c_p->catches and blanks the Y slot. In DREAM, pops
    /// the catch_stack entry.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab try_end/1.
    /// Semantics: c_p->catches--; make_blank($Y);
    /// Opcode helper for [`Instruction::TryEnd`] (extracted iter 42 Stage 2).
    fn op_try_end(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.catch_stack.pop();
        self.process.module_catch_stack.pop();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = Term(Repr::Nil);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// raise/2 -- re-raise an exception using class from X[0].
    ///
    /// Emitted as opcode 108 (`raise/2`) at the re-raise point in a
    /// try/catch handler when the exception class does not match the
    /// catch clause (the "unhandled" branch).
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_raise.
    /// Semantics: raise_trace = x(2); raise_value = x(1);
    ///            goto find_func_info;
    ///
    /// DREAM: reconstruct the Exception from X[0] (class atom), `reason`
    /// operand (value), `trace` operand (ignored until stack-trace
    /// machinery lands at G2). Routes through catch_stack if present.
    /// Opcode helper for [`Instruction::Raise`] (extracted iter 42 Stage 2).
    fn op_raise(
        &mut self,
        reason: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let reason_val = eval_operand(reason, self.process)?;
        // Reconstruct exception class from X[0] (set by try_case).
        let class_term = self.process.x_regs[0].clone();
        let exc = match &class_term.0 {
            Repr::Atom(a) if a.atom().as_str() == "throw" => {
                dreamvm_error::Exception::throw(reason_val)
            }
            Repr::Atom(a) if a.atom().as_str() == "exit" => {
                dreamvm_error::Exception::exit(reason_val)
            }
            Repr::Atom(a) if a.atom().as_str() == "error" => {
                dreamvm_error::Exception::error(reason_val)
            }
            // X[0] can hold anything when this opcode is reached via the
            // `erlang:raise/3` BIF call (the BEAM compiler emits opcode 108
            // for that BIF; the caller supplies the class as an ordinary
            // argument and any atom is legal at the source-language level).
            // OTP's `erts_sanitize_freason` silently coerces an unknown
            // class to `error`; mirror that. (Previously a `debug_assert!`
            // here panicked on Phoenix code paths that legitimately reach
            // raise/2 with a non-class X[0].)
            _ => dreamvm_error::Exception::error(reason_val),
        };
        Err(InterpError::Exception(exc))
    }

    /// make_fun3 {lambda, dst, env_list} -- allocate a closure.
    ///
    /// Reads env operands from the instruction, builds a FunClosure,
    /// and stores it in `dst`. No call frame is pushed; this is a
    /// heap allocation, not a call.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_make_fun3.
    /// Semantics: allocate ErlFunThing; fill env slots.
    /// Opcode helper for [`Instruction::MakeFun3`] (extracted iter 42 Stage 2).
    #[allow(clippy::too_many_arguments)]
    fn op_make_fun3(
        &mut self,
        mod_idx: &AtomIndex,
        fun_idx: &AtomIndex,
        arity: &u32,
        fun_label: &u32,
        num_free: &u32,
        dst: &Register,
        env: &Vec<Operand>,
        index: &u32,
        old_uniq: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Evaluate env operands into a Vec<Term>.
        let mut captured: Vec<Term> = Vec::with_capacity(*num_free as usize);
        for env_op in env {
            captured.push(eval_operand(env_op, self.process)?);
        }
        // `arity` in the IR MakeFun3 instruction is the callable arity
        // (total FunT arity minus num_free), already adjusted by the
        // lowerer. Store it directly; CallFun/CallFun2 compare against
        // this value to verify argument count.
        //
        // Populate `new_uniq` from the module's precomputed MD5 checksum
        // (`DreamModule::metadata.md5`). OTP does the same: `emu_load.c:648`
        // passes `stp->beam.checksum` (the module MD5) to `erts_fun_entry_put`,
        // which stores it in `ErlFunEntry.uniq`. `fun_info(Fun, new_uniq)`
        // then returns it as a 16-byte binary (`erl_bif_info.c:3958-3961`).
        // A zero md5 means "not preserved" (hand-synthesised module); map
        // that to None so fun_info returns `undefined` rather than <<0,0,...>>.
        let new_uniq = {
            let md5 = module.metadata.md5;
            if md5 == [0u8; 16] {
                None
            } else {
                Some(Box::new(md5))
            }
        };
        let closure = FunClosure {
            module: mod_idx.clone(),
            function: fun_idx.clone(),
            arity: *arity,
            fun_label: *fun_label,
            env: captured,
            index: *index,
            old_uniq: *old_uniq,
            new_uniq,
            // `make_fun3` builds a local closure (NEW_FUN_EXT).
            kind: dreamvm_term::FunKind::Local,
            // OTP stamps the creating self.process's pid into the
            // `ErlFunThing` at make_fun time (`external.c` enc_term
            // NEW_FUN_EXT reads it back). Capture it here so a later
            // term_to_binary / distribution send round-trips faithfully.
            creator: Some(self.process.pid.clone()),
        };
        let fun_term = Term::fun(closure);
        match dst {
            Register::X(idx) => {
                self.process.x_regs[*idx as usize] = fun_term;
            }
            Register::Y(idx) => {
                let y_top = self.process.y_top;
                let pos = *idx as usize;
                if pos < y_top {
                    self.process.y_stack[y_top - 1 - pos] = fun_term;
                }
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// call_fun {arity} -- invoke the fun in X[arity] with X[0..arity-1].
    ///
    /// X[arity] must be a Repr::Fun. On entry to the closure body,
    /// X[0..arity-1] are the arguments; X[arity..arity+num_free] are the
    /// captured env values (bound by this dispatch arm before jumping).
    ///
    /// Raises error:badfun if X[arity] is not a fun.
    /// Raises error:badarity if the fun's arity doesn't match.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun.
    /// OTP call_fun semantics: beam_common.c:1650-1706.
    /// Opcode helper for [`Instruction::CallFun`] (extracted iter 42 Stage 2).
    fn op_call_fun(
        &mut self,
        arity: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let arity_usize = *arity as usize;
        let fun_term = self.process.x_regs[arity_usize].clone();
        self.dispatch_call_fun_term(fun_term, *arity, "CallFun", true)
    }

    /// Shared dispatch body for `CallFun` and `CallFun2`. Both opcodes
    /// resolve to "invoke this closure with N args from X[0..N]"; they
    /// differ only in how the closure-Term is obtained (X register slot
    /// vs annotated register operand), in whether dispatch traces fire,
    /// and in the autoload label string. Factor the body here so the
    /// closure-resolution rules (badfun, badarity, env binding, external
    /// fun BIF/process-bif/module-table precedence, regular-closure
    /// cross-module dispatch, autoload-on-miss) live in exactly one
    /// place.
    fn dispatch_call_fun_term(
        &mut self,
        fun_term: Term,
        arity: u32,
        label: &'static str,
        trace: bool,
    ) -> Result<DispatchStep, InterpError> {
        let arity_usize = arity as usize;
        let closure = match &fun_term.0 {
            Repr::Fun(f) => f.as_ref().clone(),
            _ => {
                let exc = dreamvm_error::Exception::badfun_no_interner(fun_term);
                return Err(InterpError::Exception(exc));
            }
        };
        if closure.arity as usize != arity_usize {
            let args_list = (0..arity_usize).rev().fold(Term(Repr::Nil), |acc, i| {
                Term(Repr::Cons(Box::new((self.process.x_regs[i].clone(), acc))))
            });
            let exc = dreamvm_error::Exception::badarity_no_interner(fun_term, args_list);
            return Err(InterpError::Exception(exc));
        }
        // Bind captured env into X[arity..arity+num_free].
        for (i, env_t) in closure.env.iter().enumerate() {
            self.process.x_regs[arity_usize + i] = env_t.clone();
        }
        // Sentinel fun_label = u32::MAX means external fun (from make_fun/3:
        // `fun M:F/A`). Dispatch via BIF table first (BEAM-faithful
        // precedence, Phase 0 task #71) so a `fun lists:member/2` resolves
        // to the native BIF rather than the auto-loaded `nif_error` stub
        // body; otherwise via module_table (G1b).
        if closure.fun_label == u32::MAX {
            let mod_name = closure.module.atom().as_str().to_owned();
            let fun_name = closure.function.atom().as_str().to_owned();
            if let Some(bif_ref) = self.bif_table.lookup(&mod_name, &fun_name, arity) {
                if trace {
                    trace_dispatch(label, &mod_name, &fun_name, arity, DispatchOutcome::Bif);
                }
                let args: Vec<Term> = (0..arity_usize)
                    .map(|i| self.process.x_regs[i].clone())
                    .collect();
                match self.bif_table.dispatch(bif_ref, &args) {
                    Ok(BifReturn::Term(result)) => {
                        self.process.x_regs[0] = result;
                        self.process.ip += 1;
                    }
                    Ok(BifReturn::Trap(future)) => {
                        return Err(InterpError::Trapped {
                            resume_ip: self.process.ip + 1,
                            future: DebugFuture(future),
                        });
                    }
                    Ok(BifReturn::ApplyFunCall { cont }) => {
                        return Err(InterpError::ApplyFunRequested {
                            closure_entry_ip: self.process.ip,
                            resume_ip: self.process.ip + 1,
                            cont: Box::new(cont),
                        });
                    }
                    Err(exc) => return Err(InterpError::Exception(exc)),
                }
            } else if let Some(idx) = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.process_bif_table.lookup(&mod_name, &fun_name, arity))
            {
                if trace {
                    trace_dispatch(
                        label,
                        &mod_name,
                        &fun_name,
                        arity,
                        DispatchOutcome::ProcessBif,
                    );
                }
                let args: Vec<Term> = (0..arity_usize)
                    .map(|i| self.process.x_regs[i].clone())
                    .collect();
                let ctx = self.proc_ctx.as_mut().expect("checked above");
                match ctx
                    .process_bif_table
                    .dispatch(idx, &self.process.pid, &args, ctx.table)
                {
                    Ok(BifReturn::Term(result)) => {
                        self.process.x_regs[0] = result;
                        self.process.ip += 1;
                    }
                    Ok(BifReturn::Trap(future)) => {
                        return Err(InterpError::Trapped {
                            resume_ip: self.process.ip + 1,
                            future: DebugFuture(future),
                        });
                    }
                    Ok(BifReturn::ApplyFunCall { cont }) => {
                        return Err(InterpError::ApplyFunRequested {
                            closure_entry_ip: self.process.ip,
                            resume_ip: self.process.ip + 1,
                            cont: Box::new(cont),
                        });
                    }
                    Err(exc) => return Err(InterpError::Exception(exc)),
                }
                ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
            } else {
                // Not a native BIF: dispatch into the user module.
                let dispatched = if let Some(ctx) = self.proc_ctx.as_mut() {
                    if let Some(ref mt) = ctx.module_table {
                        if let Some(target_mod) = mt.get(&closure.module) {
                            let entry =
                                find_function_entry_ip(target_mod, &closure.function, arity);
                            if let Some(ip) = entry {
                                if trace {
                                    trace_dispatch(
                                        label,
                                        &mod_name,
                                        &fun_name,
                                        arity,
                                        DispatchOutcome::UserModule,
                                    );
                                }
                                self.process.call_stack.push(ReturnFrame {
                                    return_ip: self.process.ip + 1,
                                    return_module: Some(Arc::clone(&self.cur_module)),
                                    caller_y_top: self.process.y_top,
                                });
                                self.cur_module = Arc::clone(target_mod);
                                self.process.ip = ip;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !dispatched {
                    // Phase 4 iter 51: try autoload before declaring badfun.
                    // External funs whose target module hasn't been
                    // first-touched by a regular CallExt aren't yet in
                    // module_table; surfaced by `&Logger.default_formatter/0`
                    // in `Elixir.Logger.App:add_elixir_handler/1`.
                    let autoload_possible = self.proc_ctx.is_some()
                        && !self.process.autoload_already_failed(&closure.module);
                    if autoload_possible {
                        let args_list = (0..arity_usize).rev().fold(Term(Repr::Nil), |acc, i| {
                            Term(Repr::Cons(Box::new((self.process.x_regs[i].clone(), acc))))
                        });
                        return self.signal_autoload(
                            label,
                            closure.module.clone(),
                            closure.function.clone(),
                            arity,
                            args_list,
                            true,
                        );
                    }
                    let exc = dreamvm_error::Exception::badfun_no_interner(fun_term);
                    return Err(InterpError::Exception(exc));
                }
            }
        } else {
            // Regular closure: cross-module-safe dispatch.
            //
            // A closure created in module A and invoked from a BIF called by
            // a process whose home module is B must dispatch into A's
            // instruction stream, not B's. The previous "intra-module
            // dispatch" path resolved the label against `self.cur_module`,
            // which is the *caller's* module -- correct when caller == owner
            // but catastrophic when a fun defined in module A is passed to
            // `lists:map` (cur_module = `lists`) and the label lands on a
            // random offset of `lists.beam`.
            //
            // The bug surfaced as the Phase 4 Logger.Formatter:compile/1
            // divergence: the for-comprehension lambda was defined in
            // `Logger.Formatter` but invoked from `:lists.map` (via
            // `Elixir.Enum:map/2`'s `is_list` clause); the label resolved
            // against `lists.beam` and the lambda body executed whatever
            // happened to live at that offset -- the
            // `@deprecated`-attribute literal of `Elixir.Enum`, returned
            // verbatim for every input element.
            //
            // The cross-module shape mirrors `apply_fun_inner`'s regular-
            // closure arm: prefer the live `self.cur_module` if it matches,
            // otherwise consult `module_table`.
            let target_module_opt: Option<Arc<DreamModule>> =
                if self.cur_module.name == closure.module {
                    Some(Arc::clone(&self.cur_module))
                } else {
                    self.process
                        .module_table
                        .as_ref()
                        .and_then(|mt| mt.get(&closure.module))
                        .map(Arc::clone)
                };
            // Module not loaded yet -- signal autoload so the dispatcher's
            // outer loop loads + re-executes this CallFun. Mirrors the
            // external-fun autoload-on-miss arm above.
            let Some(target_module) = target_module_opt else {
                let autoload_possible = self.proc_ctx.is_some()
                    && !self.process.autoload_already_failed(&closure.module);
                if autoload_possible {
                    let args_list = (0..arity_usize).rev().fold(Term(Repr::Nil), |acc, i| {
                        Term(Repr::Cons(Box::new((self.process.x_regs[i].clone(), acc))))
                    });
                    return self.signal_autoload(
                        label,
                        closure.module.clone(),
                        closure.function.clone(),
                        arity,
                        args_list,
                        true,
                    );
                }
                let exc = dreamvm_error::Exception::badfun_no_interner(fun_term);
                return Err(InterpError::Exception(exc));
            };
            self.process.call_stack.push(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module: Some(Arc::clone(&self.cur_module)),
                caller_y_top: self.process.y_top,
            });
            let entry_ip = resolve_label(&target_module, Label(closure.fun_label))?;
            self.process.ip = entry_ip;
            self.cur_module = target_module;
        }
        Ok(DispatchStep::Continue)
    }

    /// call_fun2 {tag, arity, fun_reg} -- call fun with static annotation.
    ///
    /// Identical to call_fun at the interpreted level. The `tag` operand
    /// carries a Lambda or Atom annotation for the JIT; DREAM ignores it.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun2.
    /// Opcode helper for [`Instruction::CallFun2`] (extracted iter 42 Stage 2).
    fn op_call_fun2(
        &mut self,
        arity: &u32,
        fun_reg: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let fun_term = eval_register(*fun_reg, self.process)?;
        self.dispatch_call_fun_term(fun_term, *arity, "CallFun2", false)
    }

    /// apply {arity} -- call M:F(args) where M=X[arity], F=X[arity+1].
    ///
    /// X[0..arity-1] are the arguments; X[arity]=Module atom;
    /// X[arity+1]=Function atom. Dispatches via the module's function
    /// table (intra-module) or raises error:badarg if M/F are not atoms
    /// or the function is not found in this module.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_apply.
    /// Semantics: M = reg(arity); F = reg(arity+1); call M:F(X[0..arity-1]).
    ///
    /// At v0.4: only intra-module calls are supported (same module).
    /// Inter-module calls (e.g. M:F where M is a different loaded module)
    /// return UnsupportedInstruction; deferred to when module registry lands.
    /// Opcode helper for [`Instruction::Apply`] (extracted iter 42 Stage 2).
    fn op_apply(&mut self, arity: &u32, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let arity_usize = *arity as usize;
        let mod_term = self.process.x_regs[arity_usize].clone();
        let fun_term_arg = self.process.x_regs[arity_usize + 1].clone();
        // Both M and F must be atoms.
        let (mod_idx, fun_idx) = match (&mod_term.0, &fun_term_arg.0) {
            (Repr::Atom(m), Repr::Atom(f)) => (m.clone(), f.clone()),
            _ => {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            }
        };
        // BEAM-faithful precedence (Phase 0, task #71): a function
        // registered as a native BIF wins over an auto-loaded `.beam`
        // body. OTP `.beam` files compiled from C-BIF declarations
        // carry an `erlang:nif_error(undef)` stub body; executing that
        // stub would derail the boot. So check the BIF tables BEFORE
        // the module table. If the MFA is not a native BIF, fall
        // through to the user-module / auto-load path.
        //
        // OTP source: erts/emulator/beam/beam_common.c i_apply.
        let mod_name_str = mod_idx.atom().as_str().to_owned();
        let fun_name_str = fun_idx.atom().as_str().to_owned();
        let args: Vec<Term> = (0..arity_usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();
        if let Some(bif_ref) = self.bif_table.lookup(&mod_name_str, &fun_name_str, *arity) {
            trace_dispatch(
                "Apply",
                &mod_name_str,
                &fun_name_str,
                *arity,
                DispatchOutcome::Bif,
            );
            match self.bif_table.dispatch(bif_ref, &args) {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    self.process.ip += 1;
                }
                Ok(BifReturn::Trap(future)) => {
                    return Err(InterpError::Trapped {
                        resume_ip: self.process.ip + 1,
                        future: DebugFuture(future),
                    });
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    return Err(InterpError::ApplyFunRequested {
                        closure_entry_ip: self.process.ip,
                        resume_ip: self.process.ip + 1,
                        cont: Box::new(cont),
                    });
                }
                Err(exc) => return Err(InterpError::Exception(exc)),
            }
        } else if let Some(idx) = self.proc_ctx.as_ref().and_then(|ctx| {
            ctx.process_bif_table
                .lookup(&mod_name_str, &fun_name_str, *arity)
        }) {
            trace_dispatch(
                "Apply",
                &mod_name_str,
                &fun_name_str,
                *arity,
                DispatchOutcome::ProcessBif,
            );
            let ctx = self.proc_ctx.as_mut().expect("checked above");
            match ctx
                .process_bif_table
                .dispatch(idx, &self.process.pid, &args, ctx.table)
            {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    self.process.ip += 1;
                }
                Ok(BifReturn::Trap(future)) => {
                    return Err(InterpError::Trapped {
                        resume_ip: self.process.ip + 1,
                        future: DebugFuture(future),
                    });
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    return Err(InterpError::ApplyFunRequested {
                        closure_entry_ip: self.process.ip,
                        resume_ip: self.process.ip + 1,
                        cont: Box::new(cont),
                    });
                }
                Err(exc) => return Err(InterpError::Exception(exc)),
            }
            ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
        } else {
            // Not a native BIF: fall back to user-module dispatch.
            // When M is in the loaded module set (or is the current
            // module) push a cross-module ReturnFrame and jump. When M
            // is absent, signal auto-load (re-running this apply re-
            // reads M/F/args from the same registers, untouched).
            let in_module_table = if mod_idx == module.name {
                true
            } else if let Some(ctx) = self.proc_ctx.as_ref() {
                ctx.module_table
                    .as_ref()
                    .map(|mt| mt.contains_key(&mod_idx))
                    .unwrap_or(false)
            } else {
                false
            };
            if in_module_table {
                let target_mod_arc: Arc<DreamModule> = if mod_idx == module.name {
                    Arc::clone(&self.cur_module)
                } else {
                    let ctx = self.proc_ctx.as_ref().expect(
                        "Apply: in_module_table is only true with a proc_ctx + module_table",
                    );
                    let mt = ctx
                        .module_table
                        .as_ref()
                        .expect("Apply: in_module_table check passed, so ctx.module_table is Some");
                    let m = mt
                        .get(&mod_idx)
                        .expect("Apply: in_module_table check passed, so mod_idx is present in mt");
                    Arc::clone(m)
                };
                let func_ir = target_mod_arc
                    .functions
                    .iter()
                    .find(|fi| fi.name == fun_idx && fi.arity == *arity);
                match func_ir {
                    Some(fi) => {
                        trace_dispatch(
                            "Apply",
                            &mod_name_str,
                            &fun_name_str,
                            *arity,
                            DispatchOutcome::UserModule,
                        );
                        let entry_ip = resolve_label(&target_mod_arc, fi.entry)?;
                        let cross_module = mod_idx != module.name;
                        self.process.call_stack.push(ReturnFrame {
                            return_ip: self.process.ip + 1,
                            return_module: if cross_module {
                                Some(Arc::clone(&self.cur_module))
                            } else {
                                None
                            },
                            caller_y_top: self.process.y_top,
                        });
                        if cross_module {
                            self.cur_module = target_mod_arc;
                        }
                        self.process.ip = entry_ip;
                    }
                    None => {
                        trace_dispatch(
                            "Apply",
                            &mod_name_str,
                            &fun_name_str,
                            *arity,
                            DispatchOutcome::Undef,
                        );
                        // Use the actual args list (not integer arity) for the
                        // synthetic undef top frame, matching OTP's `build_stacktrace`
                        // behaviour for the top frame (OTP: `EXF_ARGLIST` flag).
                        let args_term = {
                            let mut list = Term(Repr::Nil);
                            for arg in args.iter().rev() {
                                list = Term(Repr::Cons(Box::new((arg.clone(), list))));
                            }
                            list
                        };
                        return Err(InterpError::Exception(
                            dreamvm_error::Exception::undef_with_mfa_no_interner(
                                Term(Repr::Atom(mod_idx.clone())),
                                Term(Repr::Atom(fun_idx.clone())),
                                args_term,
                            ),
                        ));
                    }
                }
            } else if let Some(ctx) = self.proc_ctx.as_ref() {
                return self.signal_autoload(
                    "Apply",
                    mod_idx.clone(),
                    fun_idx.clone(),
                    *arity,
                    Term(Repr::Int(*arity as i64)),
                    ctx.code_server.is_some(),
                );
            } else {
                // No self.proc_ctx: no code server reachable, no auto-load
                // possible -- raise undef directly (OTP: no code path).
                trace_dispatch(
                    "Apply",
                    &mod_name_str,
                    &fun_name_str,
                    *arity,
                    DispatchOutcome::Undef,
                );
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::undef_with_mfa_no_interner(
                        Term(Repr::Atom(mod_idx.clone())),
                        Term(Repr::Atom(fun_idx.clone())),
                        {
                            let mut list = Term(Repr::Nil);
                            for arg in args.iter().rev() {
                                list = Term(Repr::Cons(Box::new((arg.clone(), list))));
                            }
                            list
                        },
                    ),
                ));
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// apply_last {arity, dealloc} -- tail-call M:F(args) then deallocate.
    ///
    /// Like apply but a tail call: deallocates `dealloc` Y-slots from the
    /// top of the stack before dispatching (no return frame pushed).
    ///
    /// BIF fallback: same as Apply -- when M is not a user module, try
    /// self.bif_table then process_bif_table. The "tail call" vs "call" distinction
    /// does not apply to BIFs (they return inline), so a BIF match here
    /// behaves identically to CallExt: store result in X[0] and advance IP.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_apply_last.
    /// Opcode helper for [`Instruction::ApplyLast`] (extracted iter 42 Stage 2).
    fn op_apply_last(
        &mut self,
        arity: &u32,
        dealloc: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let arity_usize = *arity as usize;
        let mod_term = self.process.x_regs[arity_usize].clone();
        let fun_term_arg = self.process.x_regs[arity_usize + 1].clone();
        let (mod_idx, fun_idx) = match (&mod_term.0, &fun_term_arg.0) {
            (Repr::Atom(m), Repr::Atom(f)) => (m.clone(), f.clone()),
            _ => {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            }
        };
        let mod_name_str = mod_idx.atom().as_str().to_owned();
        let fun_name_str = fun_idx.atom().as_str().to_owned();
        let is_native_bif = self
            .bif_table
            .lookup(&mod_name_str, &fun_name_str, *arity)
            .is_some()
            || self
                .proc_ctx
                .as_ref()
                .map(|ctx| {
                    ctx.process_bif_table
                        .lookup(&mod_name_str, &fun_name_str, *arity)
                        .is_some()
                })
                .unwrap_or(false);
        let in_module_table = if mod_idx == module.name {
            true
        } else if let Some(ctx) = self.proc_ctx.as_ref() {
            ctx.module_table
                .as_ref()
                .map(|mt| mt.contains_key(&mod_idx))
                .unwrap_or(false)
        } else {
            false
        };
        // D1b auto-load hook (apply_last/3): if the MFA is neither a
        // native BIF nor in a loaded user module, signal the scheduler
        // to resolve M.beam on the code path and RE-RUN this
        // instruction. This MUST happen BEFORE the destructive Y-slot
        // deallocate below; re-running it after a load would double-pop
        // the stack. NoFile -> the scheduler injects undef and re-runs.
        if !is_native_bif && !in_module_table {
            let can_autoload = self
                .proc_ctx
                .as_ref()
                .map(|ctx| ctx.code_server.is_some())
                .unwrap_or(false);
            return self.signal_autoload(
                "ApplyLast",
                mod_idx.clone(),
                fun_idx.clone(),
                *arity,
                Term(Repr::Int(*arity as i64)),
                can_autoload,
            );
        }
        // Deallocate Y-slots before the tail call. Native BIFs return
        // inline (no callee frame uses the deallocated slots) and the
        // user-module branch tail-jumps into the callee, which expects
        // the caller's frame already popped.  Move the watermark down;
        // do NOT truncate y_stack so latent data is preserved.
        let dealloc_n = *dealloc as usize;
        self.process.y_top = self.process.y_top.saturating_sub(dealloc_n);
        // BEAM-faithful precedence (Phase 0, task #71): native BIF wins
        // over an auto-loaded `.beam` body (whose body is an
        // `erlang:nif_error(undef)` stub for C-BIF declarations). Check
        // the BIF tables BEFORE the module table.
        let args: Vec<Term> = (0..arity_usize)
            .map(|i| self.process.x_regs[i].clone())
            .collect();
        if let Some(bif_ref) = self.bif_table.lookup(&mod_name_str, &fun_name_str, *arity) {
            trace_dispatch(
                "ApplyLast",
                &mod_name_str,
                &fun_name_str,
                *arity,
                DispatchOutcome::Bif,
            );
            match self.bif_table.dispatch(bif_ref, &args) {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    self.process.ip += 1;
                }
                Ok(BifReturn::Trap(future)) => {
                    return Err(InterpError::Trapped {
                        resume_ip: self.process.ip + 1,
                        future: DebugFuture(future),
                    });
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    return Err(InterpError::ApplyFunRequested {
                        closure_entry_ip: self.process.ip,
                        resume_ip: self.process.ip + 1,
                        cont: Box::new(cont),
                    });
                }
                Err(exc) => return Err(InterpError::Exception(exc)),
            }
        } else if let Some(idx) = self.proc_ctx.as_ref().and_then(|ctx| {
            ctx.process_bif_table
                .lookup(&mod_name_str, &fun_name_str, *arity)
        }) {
            trace_dispatch(
                "ApplyLast",
                &mod_name_str,
                &fun_name_str,
                *arity,
                DispatchOutcome::ProcessBif,
            );
            let ctx = self.proc_ctx.as_mut().expect("checked above");
            match ctx
                .process_bif_table
                .dispatch(idx, &self.process.pid, &args, ctx.table)
            {
                Ok(BifReturn::Term(result)) => {
                    self.process.x_regs[0] = result;
                    self.process.ip += 1;
                }
                Ok(BifReturn::Trap(future)) => {
                    return Err(InterpError::Trapped {
                        resume_ip: self.process.ip + 1,
                        future: DebugFuture(future),
                    });
                }
                Ok(BifReturn::ApplyFunCall { cont }) => {
                    return Err(InterpError::ApplyFunRequested {
                        closure_entry_ip: self.process.ip,
                        resume_ip: self.process.ip + 1,
                        cont: Box::new(cont),
                    });
                }
                Err(exc) => return Err(InterpError::Exception(exc)),
            }
            ctx.signal_wakeups.extend(ctx.table.take_pending_wakeups());
        } else if in_module_table {
            let target_mod_arc: Arc<DreamModule> = if mod_idx == module.name {
                Arc::clone(&self.cur_module)
            } else {
                let ctx = self.proc_ctx.as_ref().expect(
                    "ApplyLast: in_module_table is only true with a proc_ctx + module_table",
                );
                let mt = ctx
                    .module_table
                    .as_ref()
                    .expect("ApplyLast: in_module_table check passed, so ctx.module_table is Some");
                let m = mt
                    .get(&mod_idx)
                    .expect("ApplyLast: in_module_table check passed, so mod_idx is present in mt");
                Arc::clone(m)
            };
            let func_ir = target_mod_arc
                .functions
                .iter()
                .find(|fi| fi.name == fun_idx && fi.arity == *arity);
            match func_ir {
                Some(fi) => {
                    trace_dispatch(
                        "ApplyLast",
                        &mod_name_str,
                        &fun_name_str,
                        *arity,
                        DispatchOutcome::UserModule,
                    );
                    let entry_ip = resolve_label(&target_mod_arc, fi.entry)?;
                    if mod_idx != module.name {
                        self.cur_module = target_mod_arc;
                    }
                    self.process.ip = entry_ip;
                }
                None => {
                    trace_dispatch(
                        "ApplyLast",
                        &mod_name_str,
                        &fun_name_str,
                        *arity,
                        DispatchOutcome::Undef,
                    );
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::undef_with_mfa_no_interner(
                            Term(Repr::Atom(mod_idx.clone())),
                            Term(Repr::Atom(fun_idx.clone())),
                            self.args_list_for_undef(*arity),
                        ),
                    ));
                }
            }
        } else {
            // Reached only when the autoload signal above was a no-op
            // (no code server reachable) -- raise undef directly.
            trace_dispatch(
                "ApplyLast",
                &mod_name_str,
                &fun_name_str,
                *arity,
                DispatchOutcome::Undef,
            );
            return Err(InterpError::Exception(
                dreamvm_error::Exception::undef_with_mfa_no_interner(
                    Term(Repr::Atom(mod_idx.clone())),
                    Term(Repr::Atom(fun_idx.clone())),
                    self.args_list_for_undef(*arity),
                ),
            ));
        }
        Ok(DispatchStep::Continue)
    }

    /// ==================================================================
    /// v0.4 A1d -- test_arity guard + receive-marker no-ops + binary-match stubs
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// test_arity {fail, src, arity} -- tuple arity guard.
    ///
    /// Branches to `fail` if the tuple in `src` does not have exactly
    /// `arity` elements.  Always preceded by `is_tuple`; behaviour is
    /// undefined for non-tuples.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab test_arity/3.
    /// Semantics: if (*tuple_val($Src) != MakeArityVal($Arity)) FAIL.
    /// Opcode helper for [`Instruction::TestArity`] (extracted iter 42 Stage 2).
    fn op_test_arity(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::test_arity(self.process, &self.cur_module, *fail, src, *arity)?;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_reserve {dst} -- reserve a receive marker slot.
    ///
    /// At v0.4 DREAM does not implement the selective-receive marker
    /// optimisation. OTP's `erts_msgq_recv_marker_insert` returns
    /// `am_undefined` when no marker is reserved (empty queue) and
    /// `am_new_uniq` when one is created; we always return `am_undefined`,
    /// which is the faithful "no marker" sentinel and matches what an
    /// observer would see. `recv_marker_bind`/`use`/`clear` gate on
    /// is_small/is_big/is_internal_ref, so an atom slot is inert there --
    /// identical effect to nil but BEAM-observable-correct.
    /// The receive loop via `loop_rec`/`wait` is unaffected.
    ///
    /// OTP source: erts/emulator/beam/emu/msg_instrs.tab
    /// recv_marker_reserve(Dst) { $Dst = erts_msgq_recv_marker_insert(c_p); }
    /// Opcode helper for [`Instruction::RecvMarkerReserve`] (extracted iter 42 Stage 2).
    fn op_recv_marker_reserve(
        &mut self,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        static UNDEFINED: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let undefined = UNDEFINED
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is a valid atom")
            })
            .clone();
        store_register(*dst, Term::atom(undefined), self.process)?;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_bind {marker, reference} -- bind marker to reference.
    ///
    /// No-op at v0.4; the marker optimisation is not implemented.
    /// Opcode helper for [`Instruction::RecvMarkerBind`] (extracted iter 42 Stage 2).
    fn op_recv_marker_bind(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_clear {reference} -- release a receive marker.
    ///
    /// No-op at v0.4.
    /// Opcode helper for [`Instruction::RecvMarkerClear`] (extracted iter 42 Stage 2).
    fn op_recv_marker_clear(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_use {reference} -- activate a reserved marker.
    ///
    /// No-op at v0.4; every receive starts a full queue scan.
    /// Opcode helper for [`Instruction::RecvMarkerUse`] (extracted iter 42 Stage 2).
    fn op_recv_marker_use(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// bs_start_match3 / bs_start_match4 {fail, src, live, dst}
    ///
    /// Build a binary match context from `src` (or reuse an existing
    /// context). Branches to `fail` if `src` is not a bitstring.
    /// Opcode helper for [`Instruction::BsStartMatch3`] (extracted iter 42 Stage 2).
    fn op_bs_start_match3(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::start_match(self.process, &self.cur_module, *fail, src, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::BsStartMatch4`] (extracted iter 42 Stage 2).
    fn op_bs_start_match4(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::start_match(self.process, &self.cur_module, *fail, src, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_tail {src, dst, live}
    ///
    /// Bind the remaining bits of the match context as a sub-binary.
    /// Opcode helper for [`Instruction::BsGetTail`] (extracted iter 42 Stage 2).
    fn op_bs_get_tail(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_tail(self.process, src, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_match {fail, ctx, commands}
    ///
    /// Run the command list against the match context; branch to `fail`
    /// on any mismatch.
    /// Opcode helper for [`Instruction::BsMatch`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_bs_match(
        &mut self,
        fail: &Label,
        ctx: &Operand,
        commands: &Vec<BsMatchCommand>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::bs_match(self.process, &self.cur_module, *fail, ctx, commands)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_position {ctx, dst, live} -- save the match position.
    /// Opcode helper for [`Instruction::BsGetPosition`] (extracted iter 42 Stage 2).
    fn op_bs_get_position(
        &mut self,
        ctx: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_position(self.process, ctx, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_set_position {ctx, pos} -- restore a saved match position.
    /// Opcode helper for [`Instruction::BsSetPosition`] (extracted iter 42 Stage 2).
    fn op_bs_set_position(
        &mut self,
        ctx: &Operand,
        pos: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::set_position(self.process, ctx, pos)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_create_bin {fail, alloc, live, unit, dst, segments} --
    /// construct a binary from a typed segment list (OTP 25+ opcode).
    /// Opcode helper for [`Instruction::BsCreateBin`] (extracted iter 42 Stage 2).
    #[allow(clippy::ptr_arg)]
    fn op_bs_create_bin(
        &mut self,
        fail: &Label,
        dst: &Register,
        segments: &Vec<BsConstructSegment>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::create_bin(self.process, &self.cur_module, *fail, *dst, segments)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_skip_bits2 {fail, ms, size, unit} -- legacy skip-bits opcode
    /// (OTP genop 120). `bs_match` (OTP 25+) folds most skips into a
    /// Skip command in a command list, but the OTP 28 compiler still
    /// emits standalone bs_skip_bits2 in some binary-decoding paths
    /// (beam_lib.beam is the iter-20 surface).
    /// Opcode helper for [`Instruction::BsSkipBits2`] (extracted iter 42 Stage 2).
    fn op_bs_skip_bits2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::skip_bits2(self.process, &self.cur_module, *fail, ms, size, *unit)?;
        Ok(DispatchStep::Continue)
    }

    /// `bs_test_tail2 {fail, ms, bits}` -- assert the match context has exactly
    /// `bits` bits remaining. Branches to `fail` on mismatch; falls through on
    /// success without consuming any bits.
    ///
    /// Opcode 121. The pre-OTP-25 standalone form; OTP 25+ folds this into
    /// `ensure_exactly` inside a `bs_match` command list. Context position is
    /// unchanged on either path.
    fn op_bs_test_tail2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        bits: &u64,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::test_tail2(self.process, &self.cur_module, *fail, ms, *bits)?;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::BsMatchString`] (v0.5 Phase 6.3).
    fn op_bs_match_string(
        &mut self,
        fail: &Label,
        ms: &Operand,
        bits: &u32,
        string: &[u8],
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::match_string(self.process, &self.cur_module, *fail, ms, *bits, string)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_binary2 {fail, ms, live, size, unit, flags, dst} --
    /// legacy fixed-size binary extract from a match context. `bs_match`
    /// (OTP 25+) handles most patterns, but standalone bs_get_binary2
    /// still appears in OTP 28 stdlib modules (peer/prim_file/erlang).
    /// Opcode helper for [`Instruction::BsGetBinary2`] (extracted iter 42 Stage 2).
    #[allow(clippy::too_many_arguments)]
    fn op_bs_get_binary2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        size_all: &bool,
        unit: &u32,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_binary2(
            self.process,
            &self.cur_module,
            *fail,
            ms,
            size,
            *size_all,
            *unit,
            *dst,
        )?;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::BsGetInteger2`] (v0.5 Phase 5 iter 8).
    ///
    /// Mirrors `op_bs_get_binary2`'s shape but extracts an integer. Reads
    /// `size * unit` bits from the match context, parses per `flags`
    /// (signed/unsigned + endianness), stores to `dst`. On a length
    /// shortfall or invalid-size operand control branches to `fail`.
    #[allow(clippy::too_many_arguments)]
    fn op_bs_get_integer2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_integer2(
            self.process,
            &self.cur_module,
            *fail,
            ms,
            size,
            *unit,
            *flags,
            *dst,
        )?;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::BsGetFloat2`].
    ///
    /// Sibling of `op_bs_get_integer2`. Reads `size * unit` bits from the
    /// match context as an IEEE-754 float; bit-count must be 0, 16, 32,
    /// or 64. Invalid sizes and length shortfalls branch to `fail`.
    #[allow(clippy::too_many_arguments)]
    fn op_bs_get_float2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_float2(
            self.process,
            &self.cur_module,
            *fail,
            ms,
            size,
            *unit,
            *flags,
            *dst,
        )?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_utf8 {fail, ms, dst} -- decode one UTF-8 code point from
    /// the match context in `ms` and bind it in `dst`. Truncated /
    /// malformed input branches to `fail`. The IR has already dropped
    /// the OTP `Live` and `Flags` operands per `ops.tab:1286`.
    /// Opcode helper for [`Instruction::BsGetUtf8`] (extracted iter 42 Stage 2).
    fn op_bs_get_utf8(
        &mut self,
        fail: &Label,
        ms: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_utf8(self.process, &self.cur_module, *fail, ms, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_skip_utf8 {fail, ms} -- decode + discard one UTF-8 code point.
    /// Mirrors `bs_get_utf8` but does not bind a destination; the OTP rewrite
    /// at `ops.tab:1287` is `i_bs_get_utf8 Ms Fail x` (scratch X destination).
    /// Opcode helper for [`Instruction::BsSkipUtf8`].
    fn op_bs_skip_utf8(
        &mut self,
        fail: &Label,
        ms: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::skip_utf8(self.process, &self.cur_module, *fail, ms)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_skip_utf16 {fail, ms, flags} -- decode and discard one UTF-16 code
    /// point from the match context in `ms`. Endianness comes from `flags`.
    /// The OTP rewrite at `ops.tab:1292` routes through `bs_get_utf16` with
    /// the scratch X register as the destination; DREAM models the skip
    /// explicitly without a scratch-register convention.
    /// Opcode helper for [`Instruction::BsSkipUtf16`].
    fn op_bs_skip_utf16(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::skip_utf16(self.process, &self.cur_module, *fail, ms, *flags)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_skip_utf32 {fail, ms, flags} -- decode and discard one UTF-32 code
    /// point from the match context in `ms`. Endianness comes from `flags`.
    /// The OTP rewrite at `ops.tab:1305` uses a two-step read + validate;
    /// DREAM folds both into one commit-on-success step (same as BsGetUtf32).
    /// Opcode helper for [`Instruction::BsSkipUtf32`].
    fn op_bs_skip_utf32(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::skip_utf32(self.process, &self.cur_module, *fail, ms, *flags)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_utf16 {fail, ms, flags, dst} -- decode one UTF-16 code
    /// point (single 16-bit word or a surrogate pair) from the match
    /// context in `ms`. Endianness comes from `flags`.
    /// Opcode helper for [`Instruction::BsGetUtf16`] (extracted iter 42 Stage 2).
    fn op_bs_get_utf16(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_utf16(self.process, &self.cur_module, *fail, ms, *flags, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_get_utf32 {fail, ms, flags, dst} -- read 32 bits BE/LE per
    /// `flags`, validate it as a Unicode code point, and bind it as
    /// a small integer. OTP's read + validate_unicode_retract split
    /// is folded here into a single commit-on-success step.
    /// Opcode helper for [`Instruction::BsGetUtf32`] (extracted iter 42 Stage 2).
    fn op_bs_get_utf32(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::get_utf32(self.process, &self.cur_module, *fail, ms, *flags, *dst)?;
        Ok(DispatchStep::Continue)
    }

    /// bs_init_writable -- replace X(0) with an empty binary. The size
    /// hint X(0) previously held is discarded; DREAM's immutable binary
    /// representation can't use it.
    /// Opcode helper for [`Instruction::BsInitWritable`] (extracted iter 42 Stage 2).
    fn op_bs_init_writable(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::binary::init_writable(self.process)?;
        Ok(DispatchStep::Continue)
    }

    /// G1 type-test extensions
    /// ------------------------------------------------------------------
    ///
    /// is_ne_exact {fail, a, b} -- branch to fail if a =:= b.
    /// OTP opcode 44. Inverse of is_eq_exact.
    /// Opcode helper for [`Instruction::IsNeExact`] (extracted iter 42 Stage 2).
    fn op_is_ne_exact(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_ne_exact(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_eq {fail, a, b} -- branch to fail if a /= b (structural ==).
    /// OTP opcode 41. Uses Term::cmp_equiv_eq (numeric coercion).
    /// Opcode helper for [`Instruction::IsEq`] (extracted iter 42 Stage 2).
    fn op_is_eq(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_eq(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_ne {fail, a, b} -- branch to fail if a == b (structural /=).
    /// OTP opcode 42.
    /// Opcode helper for [`Instruction::IsNe`] (extracted iter 42 Stage 2).
    fn op_is_ne(
        &mut self,
        fail: &Label,
        a: &Operand,
        b: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_ne(self.process, &self.cur_module, *fail, a, b)?;
        Ok(DispatchStep::Continue)
    }

    /// is_float {fail, src} -- branch to fail if src is not a float.
    /// OTP opcode 46.
    /// Opcode helper for [`Instruction::IsFloat`] (extracted iter 42 Stage 2).
    fn op_is_float(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_float(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_number {fail, src} -- branch to fail if src is neither int nor float.
    /// OTP opcode 47.
    /// Opcode helper for [`Instruction::IsNumber`] (extracted iter 42 Stage 2).
    fn op_is_number(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_number(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_reference {fail, src} -- branch to fail if src is not a reference.
    /// OTP opcode 50.
    /// Opcode helper for [`Instruction::IsReference`] (extracted iter 42 Stage 2).
    fn op_is_reference(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_reference(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_port {fail, src} -- branch to fail if src is not a port.
    /// OTP opcode 51.
    /// Opcode helper for [`Instruction::IsPort`] (extracted iter 42 Stage 2).
    fn op_is_port(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_port(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_binary {fail, src} -- branch to fail if src is not a binary.
    /// OTP opcode 53.
    /// Opcode helper for [`Instruction::IsBinary`] (extracted iter 42 Stage 2).
    fn op_is_binary(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_binary(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_function {fail, src} -- branch to fail if src is not a fun.
    /// OTP opcode 77.
    /// Opcode helper for [`Instruction::IsFunction`] (extracted iter 42 Stage 2).
    fn op_is_function(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_function(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_function2 {fail, src, arity} -- fun test with arity check.
    /// OTP opcode 132.
    /// Opcode helper for [`Instruction::IsFunction2`] (extracted iter 42 Stage 2).
    fn op_is_function2(
        &mut self,
        fail: &Label,
        src: &Operand,
        arity: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let req_arity = match eval_operand(arity, self.process)?.0 {
            Repr::Int(n) => n as u32,
            _ => {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            }
        };
        let is_fun_of_arity = match &v.0 {
            Repr::Fun(f) => f.arity == req_arity,
            _ => false,
        };
        if is_fun_of_arity {
            self.process.ip += 1;
        } else if *fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        } else {
            self.process.ip = resolve_label(&self.cur_module, *fail)?;
        }
        Ok(DispatchStep::Continue)
    }

    /// is_boolean {fail, src} -- branch to fail if src is not true or false.
    /// OTP opcode 114.
    /// Opcode helper for [`Instruction::IsBoolean`] (extracted iter 42 Stage 2).
    fn op_is_boolean(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_boolean(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// is_bitstring {fail, src} -- bitstring test (treated as is_binary at v0.4).
    /// OTP opcode 122.
    /// Opcode helper for [`Instruction::IsBitstring`] (extracted iter 42 Stage 2).
    fn op_is_bitstring(
        &mut self,
        fail: &Label,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        dispatch::guards::is_bitstring(self.process, &self.cur_module, *fail, src)?;
        Ok(DispatchStep::Continue)
    }

    /// badmatch {src} -- raise error:{badmatch, Src}.
    /// OTP opcode 72.
    /// Opcode helper for [`Instruction::Badmatch`] (extracted iter 42 Stage 2).
    fn op_badmatch(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let v = eval_operand(src, self.process)?;
        let exc = dreamvm_error::Exception::badmatch_no_interner(v);
        Err(InterpError::Exception(exc))
    }

    /// raw_raise -- re-raise exception from X[0]=class, X[1]=reason, X[2]=trace.
    /// OTP opcode 161.
    /// Opcode helper for [`Instruction::RawRaise`] (extracted iter 42 Stage 2).
    fn op_raw_raise(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // X[0] = class atom (error/exit/throw), X[1] = reason, X[2] = stacktrace.
        // Re-raise as an exception. At v0.4, we use the reason from X[1]
        // and derive the class from X[0].
        let class_term = self.process.x_regs[0].clone();
        let reason = self.process.x_regs[1].clone();
        let class = match &class_term.0 {
            Repr::Atom(idx) => match idx.atom().as_str() {
                "exit" => dreamvm_error::Class::Exit,
                "throw" => dreamvm_error::Class::Throw,
                _ => dreamvm_error::Class::Error,
            },
            _ => dreamvm_error::Class::Error,
        };
        // Construct the exception using the appropriate class constructor.
        // Stacktrace (X[2]) is dropped at v0.4 (no real trace support).
        let exc = match class {
            dreamvm_error::Class::Exit => dreamvm_error::Exception::exit(reason),
            dreamvm_error::Class::Throw => dreamvm_error::Exception::throw(reason),
            dreamvm_error::Class::Error => dreamvm_error::Exception::error(reason),
        };
        Err(InterpError::Exception(exc))
    }

    /// build_stacktrace -- materialise the raw stacktrace handle in X[0]
    /// into a proper `[{M, F, A, Loc}, ...]` list. OTP opcode 153.
    ///
    /// OTP semantics: `x(0) = build_stacktrace(c_p, x(0))`. The compiler
    /// emits a `move x(2) -> x(0)` (copying the raw handle the try_case
    /// delivered into X[2]) immediately before this opcode, so on entry
    /// X[0] is the handle.
    ///
    /// DREAM has no raw stacktrace handles -- the list is materialised
    /// eagerly at raise time by `build_stacktrace_term` and stored in
    /// X[2] (and copied to X[0] by the same compiler-emitted move). The
    /// value in X[0] is therefore already the proper list this opcode
    /// would otherwise build; pass through unchanged.
    ///
    /// The previous v0.4 placeholder clobbered X[0] with `Nil`, which
    /// silently dropped every catch'd stacktrace -- the Phase 3 design
    /// pass surfaced this when the boot driver's `Class:Reason:Stack`
    /// catch reported `Stack = []` on every BIF crash even though
    /// `build_stacktrace_term` had produced a populated list at raise.
    /// Opcode helper for [`Instruction::BuildStacktrace`] (extracted iter 42 Stage 2).
    fn op_build_stacktrace(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::TryCaseEnd`] (extracted iter 42 Stage 2).
    fn op_try_case_end(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // raise error:{try_clause, Src}
        let v = eval_operand(src, self.process)?;
        let exc = dreamvm_error::Exception::try_clause_no_interner(v);
        Err(InterpError::Exception(exc))
    }

    /// Opcode helper for [`Instruction::IfEnd`] (extracted iter 42 Stage 2).
    fn op_if_end(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // raise error:if_clause
        let exc = dreamvm_error::Exception::if_clause_no_interner();
        Err(InterpError::Exception(exc))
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
    // `preemptible = false`: the free `run` surface runs to completion with no
    // scheduler to yield into (v0.1 single-call semantics). The scheduler path
    // drives processes via `Dispatcher::run`, which is preemptible.
    dispatch_loop::<LatencyPolicy>(process, module, bif_table, proc_ctx, false)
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

    // `preemptible = false`: single-call convenience with no scheduler.
    dispatch_loop::<P>(&mut process, module, bif_table, None, false)
}

// ---------------------------------------------------------------------------
// drain_signals -- shared signal-queue drain (A.15)
// ---------------------------------------------------------------------------

/// Drain and handle all pending signals for `caller_erl_pid`.
///
/// Shared by two dispatch-loop sites:
///
///   1. `LoopRec` (receive): OTP drains the middle queue at the `loop_rec__`
///      entry point before scanning the mailbox.
///   2. The reduction boundary (A.15): OTP calls `erts_proc_sig_handle_incoming`
///      from the scheduler's reduction accounting, not only at receive. A
///      non-`trap_exit` process carrying a queued abnormal-`Exit` signal must
///      therefore terminate even while running a long non-receiving loop, not
///      just when it next reaches a `receive`.
///
/// Per-signal handling is identical at both sites because the semantics are
/// the same -- only the *trigger point* differs:
///
///   - `Exit`: routed through [`SignalDispatch::deliver_exit_signal`], which
///     honours `trap_exit` (abnormal exit becomes an `{'EXIT', From, Reason}`
///     mailbox message for trap processes; a kill bypasses `trap_exit`; a
///     `normal`-reason exit to a non-trap process is silently consumed). When
///     it reports the process died, this returns `Err(Exception::exit(reason))`
///     carrying the actual exit reason (`kill` mapped to `killed`, matching
///     `erl_proc_sig_queue.c:4768-4779`), so the caller propagates the
///     termination via the normal exception path. The scheduler reads the
///     recorded exit reason from process status; link/monitor observers read
///     this term.
///   - `Down`: converted to a `{'DOWN', Ref, process, Pid, Reason}` mailbox
///     message regardless of `trap_exit`.
///   - `Monitor` / `Link` / `Unlink`: update the process's monitor/link sets.
///
/// Returns `Ok(())` when the queue is drained and the process is still alive.
///
/// OTP source: `handle_exit_signal` / `convert_prepared_down_message` and the
/// link/monitor signal handlers in `erl_proc_sig_queue.c`.
fn drain_signals(
    ctx: &mut ProcessBifCtx<'_>,
    caller_erl_pid: &erly_symbols::Pid,
) -> Result<(), InterpError> {
    loop {
        let signal = ctx
            .table
            .get_mut(caller_erl_pid)
            .and_then(|p| p.next_signal());
        match signal {
            None => break,
            Some(Signal::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
            }) => {
                // Capture the actual exit reason as a Term before
                // `deliver_exit_signal` consumes the `ExitReason`. OTP
                // preserves `xsigd->reason` through `erts_set_self_exiting`
                // and only rewrites `kill` to `killed` when the op is a direct
                // `exit/2` (`op == ERTS_SIG_Q_OP_EXIT`,
                // `erl_proc_sig_queue.c:4767`). A link-propagated kill
                // (`op == EXIT_LINKED`) keeps reason `kill`, so observers see
                // the real reason. The scheduler reads the recorded status
                // reason, not this term, but link/monitor observers must see
                // the right one -- a hardcoded `killed` would mislabel both
                // `exit(Pid, die)` and a link-propagated `kill`.
                let reason_term = if reason.is_kill() && link_exit {
                    let idx = ctx
                        .atom_table
                        .intern("kill")
                        .expect("atom table cap exceeded");
                    Term(Repr::Atom(idx))
                } else {
                    reason.term_clone(ctx.atom_table)
                };
                let died = if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    // A link-propagated exit (DOP_EXIT or local link death,
                    // ERTS_SIG_Q_OP_EXIT_LINKED) is only acted on when the link
                    // is still present in this process's link set. OTP looks the
                    // link up (`erts_link_tree_lookup`) and, if it is gone,
                    // ignores AND destroys the signal -- no death, no
                    // `{'EXIT',...}` message (`erl_proc_sig_queue.c:4674-4682`,
                    // `if (!lnk) ignore = destroy = !0;`). When the link is
                    // present it is removed before delivery
                    // (`erl_proc_sig_queue.c:4714`, `erts_link_tree_delete`).
                    // A direct `exit/2` (ERTS_SIG_Q_OP_EXIT) never consults the
                    // link set; it always applies.
                    if link_exit && !proc.links.remove(from.inner()) {
                        // Stale link: the signal has no effect. Continue draining.
                        continue;
                    }
                    SignalDispatch::deliver_exit_signal(
                        proc,
                        &from,
                        reason,
                        link_exit,
                        normal_kills,
                        ctx.atom_table,
                    )
                } else {
                    false
                };
                if died {
                    return Err(InterpError::Exception(dreamvm_error::Exception::exit(
                        reason_term,
                    )));
                }
            }
            Some(Signal::Down {
                ref_id,
                pid,
                reason,
            }) => {
                // Audit B1 (2026-06-04): gate the mailbox push on the
                // origin monitor still being live in `monitors_out`. OTP's
                // `erl_proc_sig_queue.c::handle_monitor_down` (lines
                // 1746-1770) gates on `erts_monitor_tree_lookup` finding
                // the origin; if the watcher has already called
                // `demonitor(Ref, [flush])` (which removed `monitors_
                // out[ref_id]`), an in-flight `Signal::Down` carrying the
                // same ref MUST be discarded. Without this gate
                // `flush_down_message` only scrubs the mailbox (not the
                // signal queue), so a Signal::Down already enqueued
                // by an inbound DOP_MONITOR_P_EXIT survives flush and
                // delivers a stale DOWN to the watcher.
                let still_subscribed = ctx
                    .table
                    .get(caller_erl_pid)
                    .map(|proc| proc.monitors_out.contains_key(&ref_id))
                    .unwrap_or(false);
                if !still_subscribed {
                    // Discard: matches OTP's behaviour after a
                    // demonitor pre-cleared the origin.
                    continue;
                }
                // F11: if this DOWN ref has a pending io_reply_waiters slot,
                // the GL died before replying. Fill the slot with
                // {error, terminated} so the IoReplyFuture resolves
                // immediately with an error instead of hanging until process
                // exit. OTP's execute_request/3 handles `{'DOWN', Mref, _, _,
                // _} -> {ErrorTag, terminated}` for exactly this case.
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid)
                    && let Some(slot) = proc.io_reply_waiters.remove(&ref_id)
                {
                    let terminated_atom = Term(Repr::Atom(
                        ctx.atom_table
                            .intern("terminated")
                            .expect("atom table cap exceeded"),
                    ));
                    let error_atom = Term(Repr::Atom(
                        ctx.atom_table
                            .intern("error")
                            .expect("atom table cap exceeded"),
                    ));
                    let error_term = Term(Repr::Tuple(vec![error_atom, terminated_atom]));
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(error_term);
                    }
                }
                let msg = dreamvm_process::signal_queue::down_message(
                    &ref_id,
                    &pid,
                    reason,
                    ctx.atom_table,
                );
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    proc.push_with_token(msg, None);
                    // Down is a one-shot; clear monitors_out so a later
                    // demonitor on the same ref correctly returns "already
                    // cancelled" rather than walking a stale entry.
                    proc.monitors_out.remove(&ref_id);
                }
            }
            Some(Signal::Monitor { ref_id, by }) => {
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    let observer_erl_pid = by.inner().clone();
                    proc.monitors_in.insert(ref_id, observer_erl_pid);
                }
            }
            Some(Signal::Link { from }) => {
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    let from_erl_pid = from.inner().clone();
                    proc.links.insert(from_erl_pid);
                }
            }
            Some(Signal::Unlink { from, id }) => {
                // OTP async unlink protocol: the target receives a
                // `Signal::Unlink { id, from }` and must:
                // 1. Remove `from` from its link set (if present and not
                //    already in a pending-unlink state from this process).
                //    OTP `erl_proc_sig_queue.c:6693`: `if (llnk && !ilnk->unlinking)`.
                // 2. Send `Signal::UnlinkAck { id, from: self }` back to `from`.
                //    OTP `erl_proc_sig_queue.c:6701`:
                //    `erts_proc_sig_send_unlink_ack(&c_p->common, c_p->common.id, sulnk)`.
                //
                // The `from` process keeps the link live on its side until the ack
                // arrives; an exit during the window still propagates.
                let from_erl_pid = from.inner().clone();
                let self_pid_for_ack: Option<dreamvm_term::Pid> =
                    ctx.table.get(caller_erl_pid).map(|p| p.pid.clone());
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    // Only remove if not itself in a pending-unlink state toward
                    // `from` (an in-flight unlink in the opposite direction should
                    // not be cancelled by the target's unlink signal).
                    // OTP: `if (llnk && !((ErtsILink *) llnk)->unlinking)`.
                    let initiator_unlinking_back = proc.links_unlinking.contains_key(&from_erl_pid);
                    if !initiator_unlinking_back {
                        proc.links.remove(&from_erl_pid);
                    }
                }
                // Send the ack back to `from` (the original unlink initiator).
                // The ack carries the same `id` so the initiator can correlate.
                // Skip if `from` is no longer alive (no stale enqueue on a corpse).
                if let Some(self_pid) = self_pid_for_ack
                    && ctx.table.is_alive(&from_erl_pid)
                {
                    let needs_wake = if let Some(from_proc) = ctx.table.get_mut(&from_erl_pid) {
                        from_proc.push_signal(Signal::UnlinkAck { from: self_pid, id });
                        from_proc.status == dreamvm_process::ProcessStatus::Waiting
                    } else {
                        false
                    };
                    // Wake the ack receiver if parked on a receive. The
                    // status flip + enqueue pair is what makes the wakeup
                    // observable to the scheduler -- flipping status
                    // alone leaves the process Runnable but unenqueued
                    // (the per-slot signal_wakeups drain gates on
                    // `status == Waiting`, so a pre-flipped status is
                    // silently skipped). Push to ctx.signal_wakeups
                    // instead so the drain sees a Waiting receiver and
                    // performs the flip + pool.wake atomically.
                    if needs_wake {
                        ctx.signal_wakeups.push(from_erl_pid);
                    }
                }
            }
            Some(Signal::UnlinkAck { from, id }) => {
                // OTP async unlink protocol: the initiator receives the ack and
                // removes the target from its own link set.
                //
                // OTP `erl_proc_sig_queue.c:6752`:
                //   `if (ilnk && ilnk->unlinking == sulnk->id) {
                //       erts_link_tree_delete(...); erts_link_internal_release; }`
                //
                // The ack is only acted on if `links_unlinking[from] == id`.
                // A stale ack (id mismatch or no pending entry) is silently discarded.
                // This guards against replays: e.g. the unlinker linked again after
                // receiving the ack, so the old ack must not remove the new link.
                let from_erl_pid = from.inner().clone();
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    let pending_id = proc.links_unlinking.get(&from_erl_pid).copied();
                    if pending_id == Some(id) {
                        proc.links.remove(&from_erl_pid);
                        proc.links_unlinking.remove(&from_erl_pid);
                    }
                    // Else: stale ack (id mismatch or no pending entry); discard.
                }
            }
            Some(Signal::SetGroupLeader { new_leader }) => {
                // OTP `handle_group_leader` (`erl_proc_sig_queue.c:5299`):
                // `erts_set_group_leader` sets `c_p->group_leader`.  The
                // signal carries no reply reference at the dist level (the
                // NIL ref from `dist.c:2882`), so no ack is generated here.
                if let Some(proc) = ctx.table.get_mut(caller_erl_pid) {
                    proc.group_leader = Some(new_leader.into_inner());
                }
            }
            Some(Signal::SystemTask {
                request_id,
                requester,
                kind,
            }) => {
                // v0.6 stub: deliver {RequestId, ok} to the requester without
                // performing the real task.  Real action wiring is a follow-up.
                //
                // OTP: `erts_proc_sig_handle_rpc_call` in `erl_proc_sig_queue.c`
                // executes the task body and then sends the reply.  DREAM stubs
                // the body to `ok` for all task kinds at v0.6; once GC and
                // check_process_code are fully wired the match below can be
                // extended.
                //
                // The `SystemTaskKind` is matched only to suppress an unused-
                // variable warning; the stub result is `ok` regardless of kind.
                let _kind_tag = match &kind {
                    SystemTaskKind::GarbageCollect => "garbage_collect",
                    SystemTaskKind::CheckProcessCode => "check_process_code",
                    SystemTaskKind::Other(_) => "other",
                };

                // Build the reply tuple `{RequestId, ok}` and push it into
                // the requester's mailbox.  Use the `cached_atom` macro pattern
                // for the `ok` atom via AtomTable to stay consistent with the
                // rest of the signal drain.
                let ok_atom_idx = ctx
                    .atom_table
                    .intern("ok")
                    .expect("atom table cap exceeded");
                let ok_term = Term(Repr::Atom(ok_atom_idx));
                let reply = Term(Repr::Tuple(vec![request_id, ok_term]));

                let requester_erl = requester.inner().clone();
                if let Some(req_proc) = ctx.table.get_mut(&requester_erl) {
                    req_proc.push_with_token(reply, None);
                    // Wake a parked requester so it can receive the reply.
                    if req_proc.status == dreamvm_process::ProcessStatus::Waiting {
                        req_proc.status = dreamvm_process::ProcessStatus::Runnable;
                        ctx.signal_wakeups.push(requester_erl);
                    }
                }
            }
        }
    }
    Ok(())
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
/// Preemption (A.3 / A.15): the top-level invocation (the one the scheduler
/// drives per slot) honours the reduction boundary -- it yields and handles
/// signals when the budget is exhausted. Nested invocations (the recursive
/// call from [`ProcessImpl::apply_fun`] driving a higher-order BIF's fun
/// argument) pass `preemptible = false`: a BIF is not preempted mid-execution
/// in OTP either (the yield happens at the next bytecode boundary, after the
/// BIF returns), and `apply_fun` cannot resume a parked/yielded closure body --
/// it would surface a `Yielded`/`WaitingForMessage` as an interpreter fault.
/// So a long HO-BIF callback runs to completion within the slot, which is the
/// BEAM-faithful behaviour (a BIF may overrun the reduction boundary).
fn dispatch_loop<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_>>,
    preemptible: bool,
) -> Result<Term, InterpError> {
    Dispatcher::new(process, module, bif_table, proc_ctx)
        .with_preemptible(preemptible)
        .run()
}

/// Whether an `ets:*` function is part of the full-table-scan family, whose
/// reduction cost (K3 / B5) is charged proportional to the table's object count.
///
/// These are the `select`/`match` traversals that walk every object (DREAM does
/// the whole match in one slice, ignoring `Limit` as a work bound), so without a
/// size-proportional charge a scan over a large table monopolises its scheduler
/// slot. OTP `db_select` bumps reductions per matched row and traps on a budget
/// (`erl_db.c`); DREAM approximates with an up-front charge of the scan size.
fn is_ets_scan_family(func_name: &str) -> bool {
    matches!(
        func_name,
        "select"
            | "select_count"
            | "select_delete"
            | "select_replace"
            | "match"
            | "match_object"
            | "match_delete"
    )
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
            let y_top = process.y_top;
            let idx = *idx as usize;
            if idx < y_top {
                Ok(process.y_stack[y_top - 1 - idx].clone())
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
            let y_top = process.y_top;
            if idx >= y_top {
                return Err(InterpError::RegisterOutOfBounds {
                    reg: Register::Y(idx as u16),
                });
            }
            process.y_stack[y_top - 1 - idx] = v;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Float-register bank access
// ---------------------------------------------------------------------------

/// Read float register `fr`, returning `0.0` for a never-written slot.
///
/// Loader-validated bytecode always writes a float register (via `fconv` /
/// `fmove` / a prior arith op) before reading it, so the `0.0` default is a
/// defensive fallback that never fires for valid input.
fn read_freg<P: SchedulingPolicy>(process: &ProcessImpl<P>, fr: FReg) -> f64 {
    process.fr_regs.get(fr.0 as usize).copied().unwrap_or(0.0)
}

/// Write `value` into float register `fr`, growing the bank on demand.
///
/// The bank grows to `fr + 1` slots, zero-filling any gap. The modern OTP
/// compiler addresses float registers densely from `FR0`, so growth is
/// monotone and small (the v0.5 fixtures touch FR0/FR1).
fn write_freg<P: SchedulingPolicy>(process: &mut ProcessImpl<P>, fr: FReg, value: f64) {
    let idx = fr.0 as usize;
    if idx >= process.fr_regs.len() {
        process.fr_regs.resize(idx + 1, 0.0);
    }
    process.fr_regs[idx] = value;
}

/// Coerce a term into an `f64` for `fconv`, or `None` for a non-number.
///
/// Mirrors OTP's `fconv` (`float_instrs.tab`): small integer -> `(double)`,
/// bignum -> `big_to_double`, float -> identity, anything else -> `badarith`.
fn float_of_term(t: &Term) -> Option<f64> {
    match &t.0 {
        Repr::Float(d) => Some(*d),
        Repr::Int(n) => Some(*n as f64),
        // Bignum -> double (OTP's `big_to_double`). Parsing the decimal string
        // yields the correctly-rounded nearest double without pulling a
        // `num-traits` dependency into the interpreter crate. An out-of-range
        // bignum parses to +/-inf; OTP's `big_to_double` returns `< 0` (->
        // badarith) in that case, so we reject a non-finite result.
        Repr::BigInt(n) => {
            let d: f64 = n.to_string().parse().ok()?;
            d.is_finite().then_some(d)
        }
        _ => None,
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

/// Resolve `function/arity` to its entry-IP inside `module`, or `None` if no
/// such exported function exists (or the entry label has no offset). Shared
/// by every external-fun dispatch path (`apply_fun_inner`,
/// `prepare_apply2_dispatch`, `dispatch_call_fun_term`'s external-fun arm)
/// so the by-name lookup lives in exactly one place.
fn find_function_entry_ip(
    module: &DreamModule,
    function: &dreamvm_term::AtomIndex,
    arity: u32,
) -> Option<usize> {
    module
        .functions
        .iter()
        .find(|f| f.name == *function && f.arity == arity)
        .and_then(|f| module.label_offsets.get(&f.entry).copied())
}

// ---------------------------------------------------------------------------
// raise_exception + build_stacktrace_term
// ---------------------------------------------------------------------------

/// Build a `[{M, F, A, Loc}]` stacktrace term from the interpreter call stack.
///
/// Walks the call stack (most recent first) plus the current execution position,
/// and emits one entry per frame whose function can be identified via
/// `DreamModule::function_at_ip`.
///
/// The innermost frame is the raise site: `cur_module` + `cur_ip`. Each
/// `ReturnFrame` in `call_stack` contributes a frame for its caller
/// (the address execution would return to).  Cross-module frames carry
/// `return_module`; intra-module frames inherit the module from the frame
/// above them on the stack.
///
/// Capped at `dreamvm_error::DEFAULT_BACKTRACE_SIZE` frames, matching OTP's
/// `erts_backtrace_depth` default of 8.
///
/// `top_frame_args` is the `erlang:error/2` argument list
/// ([`dreamvm_error::Exception::top_frame_args`]). When `Some`, the innermost
/// (raise-site) frame reports the materialised argument LIST as its third
/// element instead of the function arity, matching OTP `build_stacktrace`
/// (`beam_common.c:1247-1252`): `get_args_from_exc` returns the saved arglist
/// when `EXF_ARGLIST` is set. Only the top frame is affected; deeper frames
/// always report arity.
///
/// `top_frame_error_info` is the EEP-54 map from `erlang:error/3`
/// ([`dreamvm_error::Exception::top_frame_error_info`]). When `Some`, the
/// top frame's Extra proplist (4th element) is `[{error_info, Map}]` rather
/// than `[]`. Only the top frame is augmented; deeper frames always see `[]`.
///
/// OTP source: `beam_common.c::build_stacktrace` -- iterates `s->trace[]`
/// (saved continuation pointers) and calls `erts_lookup_function_info`
/// on each, building `{Mod, Fun, Arity, Loc}` tuples via `erts_build_mfa_item`,
/// with `args` and the error_info-derived `loc` supplied for the topmost item.
/// Specifically, `save_stacktrace` (beam_common.c:1030-1051) stores the error_info
/// as `[{error_info, Map}]` in `c_p->ftrace`, and `build_stacktrace`
/// (beam_common.c:1253,1285) passes it to `erts_build_mfa_item` as the `loc`
/// argument for the top frame.
fn build_stacktrace_term(
    cur_module: &DreamModule,
    cur_ip: usize,
    call_stack: &[ReturnFrame],
    top_frame_args: Option<&Term>,
    synthetic_top_frame: Option<&(Term, Term, Term)>,
    with_ip_diagnostic: bool,
    top_frame_error_info: Option<&Term>,
) -> Term {
    // Read the backtrace depth cap from the VM-wide SpawnDefaults so that
    // `erlang:system_flag(backtrace_depth, N)` takes effect on subsequent
    // exceptions.
    let cap = dreamvm_process::SpawnDefaults::get().backtrace_depth;
    let mut frames: Vec<Term> = Vec::with_capacity(cap);

    // Helper: emit one {M, F, A, Loc} tuple for the given module + ip.
    //
    // `args_override`, when `Some`, replaces the arity slot with the
    // materialised error/2 argument list (top frame only).
    //
    // `extra_proplist`, when `Some`, is used as the 4th element (the Extra /
    // Loc proplist) verbatim.  Pass `None` for all frames that should carry
    // `[]` as the location.
    //
    // OTP: `erts_build_mfa_item` (utils.c:3429) takes a `loc` argument that
    // becomes the 4th element after prepending `{file,_}` / `{line,_}` when
    // source info is available.  DREAM has no source info yet so `loc` is
    // the entire 4th element.
    let push_frame = |m: &DreamModule,
                      ip: usize,
                      args_override: Option<&Term>,
                      extra_proplist: Option<Term>,
                      frames: &mut Vec<Term>| {
        if frames.len() >= cap {
            return;
        }
        if let Some(func) = m.function_at_ip(ip) {
            let mod_term = Term(Repr::Atom(m.name.clone()));
            let fun_term = Term(Repr::Atom(func.name.clone()));
            let arity_or_args = match args_override {
                Some(args) => args.clone(),
                None => Term(Repr::Int(func.arity as i64)),
            };
            let info_term = extra_proplist.unwrap_or(Term(Repr::Nil));
            frames.push(Term(Repr::Tuple(vec![
                mod_term,
                fun_term,
                arity_or_args,
                info_term,
            ])));
        }
    };

    // Build the Extra proplist for the top (raise-site) frame.
    //
    // Priority: error_info > ip-diagnostic.  OTP only ever has one; the
    // ip-diagnostic is DREAM-internal and only appears on the uncaught path.
    // When both apply, error_info wins so the EEP-54 structure is correct
    // in the propagated exit reason.
    //
    // OTP: save_stacktrace (beam_common.c:1046) wraps the error/3 map as
    // `[{error_info, Map}]` and stores it in c_p->ftrace.  build_stacktrace
    // (beam_common.c:1285) passes it as the `loc` arg for the top frame.
    let top_extra: Option<Term> = if let Some(map) = top_frame_error_info {
        static EI_ATOM: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let ei_atom = EI_ATOM.get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"error_info").expect("error_info is a valid ASCII atom")
        });
        let ei_term = Term::atom(ei_atom.clone());
        Some(Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![ei_term, map.clone()])),
            Term(Repr::Nil),
        )))))
    } else if with_ip_diagnostic {
        // OTP-compat location: `[{ip, N}]` for the uncaught-error capture
        // path only; live BEAM code reading the stacktrace sees OTP-faithful
        // `[]`. Used by the panic-snapshot mailbox preview + wedge grep.
        static IP_ATOM: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let ip_atom = IP_ATOM.get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"ip").expect("ip is a valid ASCII atom")
        });
        let ip_term = Term::atom(ip_atom.clone());
        Some(Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![ip_term, Term::from(cur_ip as i64)])),
            Term(Repr::Nil),
        )))))
    } else {
        None
    };

    // Synthesised top frame: only set for `error:undef` raised from a
    // missing-dispatch path. OTP's `call_error_handler` routes such a
    // dispatch through `error_handler:undefined_function/3`, whose
    // stacktrace starts with `{M, F, Args, []}` for the MFA the runtime
    // failed to resolve. DREAM raises undef directly, so the synthesised
    // frame is carried on the exception (`synthetic_top_frame`) and
    // prepended here. Callers like `logger_server:call_h` match on
    // `[{Mod, Fun, Args, _} | _]` to detect "callback isn't exported"
    // versus "callback genuinely crashed".
    if let Some((m, f, args_or_arity)) = synthetic_top_frame {
        frames.push(Term(Repr::Tuple(vec![
            m.clone(),
            f.clone(),
            args_or_arity.clone(),
            Term(Repr::Nil),
        ])));
    }

    // Raise-site frame. error/2 supplies the arglist here. When a
    // `synthetic_top_frame` is present, this is the SECOND frame (the
    // actual code that triggered the failed dispatch).
    push_frame(cur_module, cur_ip, top_frame_args, top_extra, &mut frames);

    // Walk the call stack from top (most recent caller) to bottom.
    // `call_stack` is ordered bottom-to-top (index 0 = outermost), so we
    // iterate in reverse.
    let mut active_module: Option<Arc<DreamModule>> = None;
    for ret_frame in call_stack.iter().rev() {
        let m: &DreamModule = match &ret_frame.return_module {
            Some(arc) => {
                active_module = Some(Arc::clone(arc));
                arc
            }
            None => {
                // Intra-module frame: use the last cross-module module, or fall
                // back to `cur_module` (the innermost module is the right owner
                // for the first chain of intra-module frames).
                match &active_module {
                    Some(arc) => arc,
                    None => cur_module,
                }
            }
        };
        push_frame(m, ret_frame.return_ip, None, None, &mut frames);
    }

    // Materialise as an Erlang list (cons-chain), most-recent frame first.
    // Build from the tail end so the final list has most-recent frame at head.
    let mut list = Term(Repr::Nil);
    for entry in frames.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((entry, list))));
    }
    list
}

/// Build the `{Key, Value}` reply for `erlang:process_info(self(), Key)` for
/// the three execution-state keys (`current_stacktrace`, `current_function`,
/// `current_location`), reading the *running* process's live call stack.
///
/// These keys cannot be served from `dreamvm-bif-erlang` because the call
/// stack lives in `ProcessImpl` (interp, layer 7), not in the `ProcessTable`
/// (layer 6). The interpreter intercepts the self case here, where the stack
/// is in hand, and lets the generic BIF handle the cross-process case.
///
/// `cur_module` / `cur_ip` is the running position: the function that *called*
/// `process_info`. OTP's `current_function`/`current_stacktrace` deliberately
/// report the caller, not `process_info` itself, because process_info is a
/// "heavy" BIF reached only through its export entry, so the continuation
/// pointer at the top of the stack is the calling function.
/// OTP source: `erl_bif_info.c` `current_function` (uses
/// `erts_printable_return_address(rp, STACK_TOP(rp))` when `c_p == rp`) and
/// `current_stacktrace` (`include_i = 0` for self -- skips the current pc
/// since it would point at process_info/1,2).
///
/// Returns `None` when `key` is not one of the three execution-state keys, so
/// the caller falls through to ordinary process-BIF dispatch.
fn process_info_self_exec_state(
    key: &Term,
    cur_module: &DreamModule,
    cur_ip: usize,
    call_stack: &[ReturnFrame],
    pdict: &[(Term, Term)],
) -> Option<Term> {
    // Handle the `{dictionary, LookupKey}` tuple-key form (OTP
    // ERTS_PI_IX_DICTIONARY_LOOKUP) before the atom-key dispatch.
    // OTP source: `erl_bif_info.c:852` pi_args entry for `{dictionary, _}` --
    // `ERTS_PI_FLAG_KEY_TUPLE2`; `process_info_aux:ERTS_PI_IX_DICTIONARY_LOOKUP`
    // calls `erts_pd_hash_get(rp, extra)` and returns `am_undefined` when the
    // key is absent.  The result is then wrapped as `{{dictionary, Key}, Value}`
    // by the caller (pi_ix2arg + the result cons-cell in the list-form loop).
    //
    // For `self()`, pdict is live and readable here; return the real value so
    // `:dbg`'s `process_info(DbgPid, [{dictionary, node()}])` probe works.
    if let Repr::Tuple(elems) = &key.0 {
        if elems.len() == 2 {
            use erly_symbols::Atom as EAtom;
            let is_dict_key = matches!(&elems[0].0, Repr::Atom(idx)
                if idx.atom().as_str() == "dictionary");
            if is_dict_key {
                let lookup_key = &elems[1];
                // Linear scan -- same algorithm as `ProcessImpl::pdict_get`.
                // OTP `erts_pd_hash_get` uses a hash table; DREAM uses a Vec.
                // The semantics are identical: `undefined` when absent.
                let val = pdict
                    .iter()
                    .find(|(k, _)| k.cmp_equiv_eq(lookup_key))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| {
                        Term::atom(
                            EAtom::from_utf8(b"undefined")
                                .expect("undefined is a valid ASCII atom"),
                        )
                    });
                // Result is `{{dictionary, LookupKey}, Value}` -- the outer
                // 2-tuple wraps the 2-tuple key per the ALWAYS_WRAP contract
                // used in the list-form loop in `bif_process_info_inner`.
                return Some(Term(Repr::Tuple(vec![key.clone(), val])));
            }
        }
        // Non-dictionary tuple key -- not handled by this intercept.
        return None;
    }

    let key_name = match &key.0 {
        Repr::Atom(idx) => idx.atom(),
        _ => return None,
    };
    let key_str = key_name.as_str();

    match key_str {
        "current_stacktrace" => {
            // {current_stacktrace, [{M,F,A,[]}, ...]}. The running ip is the
            // caller of process_info, which is exactly where OTP starts the
            // trace for the self case (it skips the process_info pc).
            // process_info reads the live trace as a BEAM term -- callers
            // pattern-match `[{M, F, A, []} | _]` per OTP -- so the location
            // slot stays empty (no `with_ip_diagnostic`).
            let trace =
                build_stacktrace_term(cur_module, cur_ip, call_stack, None, None, false, None);
            Some(Term(Repr::Tuple(vec![key.clone(), trace])))
        }
        "current_function" | "current_location" => {
            // Derive the top frame's MFA from the running position.
            //
            // current_function: {current_function, {M, F, A}}.
            // current_location: OTP returns the MFA item with location info
            //   (`full_info`), i.e. {M, F, A, Loc}. DREAM has no source
            //   location at v0.4, so Loc = [] (matching build_stacktrace_term).
            let value = match cur_module.function_at_ip(cur_ip) {
                Some(func) => {
                    let m_term = Term(Repr::Atom(cur_module.name.clone()));
                    let f_term = Term(Repr::Atom(func.name.clone()));
                    let a_term = Term(Repr::Int(func.arity as i64));
                    if key_str == "current_function" {
                        Term(Repr::Tuple(vec![m_term, f_term, a_term]))
                    } else {
                        // current_location: {M, F, A, []}.
                        Term(Repr::Tuple(vec![m_term, f_term, a_term, Term(Repr::Nil)]))
                    }
                }
                // No identifiable frame: OTP returns `undefined`.
                None => {
                    use std::sync::OnceLock;
                    static UNDEFINED_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
                    let undef = UNDEFINED_ATOM
                        .get_or_init(|| {
                            erly_symbols::Atom::from_utf8(b"undefined")
                                .expect("undefined is a valid ASCII atom")
                        })
                        .clone();
                    dreamvm_term::Term::atom(undef)
                }
            };
            Some(Term(Repr::Tuple(vec![key.clone(), value])))
        }
        "dictionary" => {
            // `process_info(self(), dictionary)` reads the LIVE process dictionary
            // from `ProcessImpl::pdict`.  The pdict lives at layer 7 (interp) and
            // is not mirrored on `dreamvm-process::Process` (layer 6), so this
            // intercept is the only path that returns a real answer for the self case.
            //
            // Cross-process targets fall through to the layer-6 BIF, which returns
            // `[]` (the safe default; cross-process pdict reads are deferred to a
            // future v0.6 chunk once a safe snapshot mechanism is in place).
            //
            // OTP source: `erl_bif_info.c` `ERTS_PI_IX_DICTIONARY` reads
            // `rp->dictionary` and returns the elements as a list of `{K, V}` tuples.
            let mut list = Term(Repr::Nil);
            for (k, v) in pdict.iter().rev() {
                let pair = Term(Repr::Tuple(vec![k.clone(), v.clone()]));
                list = Term(Repr::Cons(Box::new((pair, list))));
            }
            Some(Term(Repr::Tuple(vec![key.clone(), list])))
        }
        "backtrace" => {
            // `{backtrace, BinaryText}` -- human-readable text backtrace as a
            // binary.  OTP produces a crash-dump-style block (newline-delimited
            // `M:F/A` lines) via `erts_print_stack`.  DREAM formats the same
            // shape from the live call stack: one `M:F/A\n` line per frame,
            // most-recent first.  No source locations (DREAM has none); each
            // line is `Mod:Fun/Arity\n`.
            //
            // This is the self-process intercept only.  Cross-process targets
            // return an empty binary (the layer-6 BIF path) because their call
            // stack lives at layer 7 and is not accessible from there.
            //
            // OTP source: `erts/emulator/beam/erl_bif_info.c`
            // `process_info_aux` `ERTS_PI_IX_BACKTRACE` calls
            // `erts_print_stack` which iterates `rp->stop` upward.
            let cap = dreamvm_error::DEFAULT_BACKTRACE_SIZE;
            let mut buf = String::new();
            let mut frames_written = 0usize;
            // Top frame: cur_module at cur_ip.
            if let Some(func) = cur_module.function_at_ip(cur_ip)
                && frames_written < cap
            {
                buf.push_str(cur_module.name.atom().as_str());
                buf.push(':');
                buf.push_str(func.name.atom().as_str());
                buf.push('/');
                buf.push_str(&func.arity.to_string());
                buf.push('\n');
                frames_written += 1;
            }
            // Call stack: most-recent (top) first, so iterate in reverse.
            let mut active_module: Option<Arc<DreamModule>> = None;
            for ret_frame in call_stack.iter().rev() {
                if frames_written >= cap {
                    break;
                }
                let m: &DreamModule = match &ret_frame.return_module {
                    Some(arc) => {
                        active_module = Some(Arc::clone(arc));
                        arc
                    }
                    None => match &active_module {
                        Some(arc) => arc,
                        None => cur_module,
                    },
                };
                if let Some(func) = m.function_at_ip(ret_frame.return_ip) {
                    buf.push_str(m.name.atom().as_str());
                    buf.push(':');
                    buf.push_str(func.name.atom().as_str());
                    buf.push('/');
                    buf.push_str(&func.arity.to_string());
                    buf.push('\n');
                    frames_written += 1;
                }
            }
            let bin = Term(Repr::Binary(buf.into_bytes()));
            Some(Term(Repr::Tuple(vec![key.clone(), bin])))
        }
        _ => None,
    }
}

/// Whether `pid_term` refers to the running process `self_pid` -- the gate for
/// serving the execution-state `process_info` keys from the interpreter.
fn process_info_targets_self(pid_term: &Term, self_pid: &Pid) -> bool {
    match &pid_term.0 {
        Repr::Pid(p) => p == self_pid,
        _ => false,
    }
}

/// Handle a raised exception, routing it to the nearest catch/try frame.
///
/// If `process.catch_stack` is non-empty, pops the topmost frame, sets up
/// X[0..=3] with the exception information, unwinds the call stack to the
/// depth it was when the frame was pushed, and returns `Ok((handler_ip, module))`
/// so the dispatch loop can resume there.
///
/// ## Register layout on handler entry
///
/// Per OTP `beam_common.c:524-545`:
///
/// - X[0] = `NON_VALUE` sentinel (signals "exception path" to `catch_end`/`try_case`)
/// - X[1] = exception reason term (the `fvalue`)
/// - X[2] = stacktrace as `[{M,F,A,[]}]` list (G2-main stacktrace materialisation)
/// - X[3] = class atom (`error`, `exit`, or `throw`)
fn raise_exception<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    exc: dreamvm_error::Exception,
) -> Result<(usize, Arc<DreamModule>), InterpError> {
    if let Some(frame) = process.catch_stack.last() {
        // Check whether unwinding to this catch frame would cross an
        // `apply_fun` barrier. The barrier is the `APPLY_FUN_RETURN_SENTINEL`
        // frame pushed by `BifProcess::apply_fun` before the recursive
        // dispatch_loop call. If the catch frame's `stack_depth` is at or
        // below such a sentinel, unwinding would (a) discard the sentinel
        // and (b) leave the inner dispatch_loop running instructions that
        // belong to the OUTER process, violating the invariant that "the
        // inner dispatch_loop runs only the closure body."
        //
        // Symptom prior to this fix: a `throw` from inside `maps:fold` /
        // `lists:foreach` / `ets:foldl` whose try-frame lived in the caller
        // would unwind past the barrier, then the inner loop would execute
        // *the caller's* post-handler code -- including any receive it
        // contained -- and propagate `WaitingForMessage` back as an
        // `apply_fun_interp_fault`. See OTP's `bif.c` `apply_fun` /
        // `beam_common.c` exception path: BEAM's `c_p->catches` interacts
        // with the C stack of `apply_fun` via the same depth check; DREAM
        // mirrors it by punting unwinding to the recursive dispatch_loop's
        // return path.
        //
        // OTP source: `erts/emulator/beam/beam_common.c::handle_error` --
        // exception unwinding stops at the BIF boundary; BIFs (including the
        // HO BIFs that call `apply_fun`) propagate the exception up.
        let target_depth = frame.stack_depth as usize;
        let crosses_apply_fun_barrier = process
            .call_stack
            .iter()
            .skip(target_depth)
            .any(|f| f.return_ip == APPLY_FUN_RETURN_SENTINEL);
        if crosses_apply_fun_barrier {
            // Leave the catch frame in place; the HO BIF (the apply_fun
            // caller) returns the exception, the outer dispatch_loop
            // re-enters raise_exception in the OUTER frame, and the catch
            // frame is consumed at the correct nesting level.
            return Err(InterpError::Exception(exc));
        }
    }
    if let Some(frame) = process.catch_stack.last().cloned() {
        // Inspect (don't pop) the catch frame. OTP `beam_common.c::
        // handle_error` finds the handler but does NOT decrement
        // `c_p->catches` -- the `try_case` opcode does that when the
        // handler runs. DREAM mirrors: leave the frame in `catch_stack`
        // and `module_catch_stack`; `TryCase` consumes them. A previous
        // model that popped here AND in `TryCase` double-popped, losing
        // the OUTER catch frame whenever an INNER catch re-raised a
        // class it didn't match (the iter-11 reproduction: a callee with
        // an inner `catch throw:R -> ...` that runs on an `error` class
        // exception falls through to a `raise` re-raise; the outer
        // catch should fire but had been silently popped here).
        let handler_module_arc = process.module_catch_stack.last().cloned();

        // Capture the stacktrace BEFORE truncating the call stack.
        //
        // OTP: `save_stacktrace` in `beam_common.c:880` is called before
        // `handle_error` unwinds the E-stack. We mirror this by building the
        // trace from the live call stack before truncation.
        //
        // G2-main post-mortem #I.
        //
        // This is the CAUGHT path: the trace lands in X[2] as a value a
        // catch handler will pattern-match. Stays OTP-faithful (`[]` loc).
        let stacktrace_term = build_stacktrace_term(
            module,
            process.ip,
            &process.call_stack,
            exc.top_frame_args.as_deref(),
            exc.synthetic_top_frame.as_deref(),
            false,
            exc.top_frame_error_info.as_deref(),
        );

        // Unwind the call stack to the depth it was at the catch/try entry.
        let target_depth = frame.stack_depth as usize;
        if process.call_stack.len() > target_depth {
            process.call_stack.truncate(target_depth);
        }
        // Restore the Y-register watermark to the depth recorded at the
        // catch/try entry.
        //
        // OTP beam_common.c:468-558 (`handle_error`) restores the E pointer
        // to the frame base of the catch entry, discarding inner Allocate
        // frames without clearing their memory -- data above E is latent and
        // accessible again if E moves back up (e.g. a second raise that
        // reaches an outer catch frame).
        //
        // DREAM mirrors this by restoring y_top (the watermark) rather than
        // truncating y_stack.  If y_stack is physically shorter than
        // y_target (should not happen in well-formed bytecode, but defensive),
        // grow it with Nil pads to keep the invariant y_stack.len() >= y_top.
        let y_target = frame.y_stack_depth as usize;
        process.y_top = y_target;
        if process.y_stack.len() < y_target {
            // Defensive: should not occur in correct bytecode.
            process.y_stack.resize(y_target, Term(Repr::Nil));
        }

        // Set up exception registers per OTP beam_common.c:524-545.
        process.x_regs[0] = Term::NON_VALUE;
        process.x_regs[1] = exc.value.clone();
        // X[2] = stacktrace as [{M,F,A,[]}] list (G2-main stacktrace materialisation).
        //
        // OTP: `beam_common.c:524` -- `reg[2] = *s` where `s` is the saved
        // stack-trace bignum pointer. On the Erlang side, `erlang:get_stacktrace/0`
        // (now superseded by the `try ... catch ... -> Stacktrace` syntax) returns
        // this value. The catch handler receives it directly as X[2].
        //
        // Also saved to `caught_stacktrace` so the `get_stacktrace/0` intercept
        // can return it even after X[2] is overwritten by BIF argument setup.
        process.caught_stacktrace = stacktrace_term.clone();
        process.x_regs[2] = stacktrace_term;
        // X[3] = class atom.
        let class_str = exc.class.as_str();
        use std::sync::OnceLock;
        static ERROR_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        static EXIT_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        static THROW_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let class_atom = match class_str {
            "error" => ERROR_ATOM
                .get_or_init(|| erly_symbols::Atom::from_utf8(b"error").expect("valid ASCII atom"))
                .clone(),
            "exit" => EXIT_ATOM
                .get_or_init(|| erly_symbols::Atom::from_utf8(b"exit").expect("valid ASCII atom"))
                .clone(),
            _ => THROW_ATOM
                .get_or_init(|| erly_symbols::Atom::from_utf8(b"throw").expect("valid ASCII atom"))
                .clone(),
        };
        process.x_regs[3] = dreamvm_term::Term::atom(class_atom);

        // The handler module: use the one stored at catch-push time if available.
        // For cross-module unwinding (exception in `gen`, handler in `proc_lib`),
        // handler_module_arc is Some(proc_lib). The handler label belongs to
        // proc_lib so we must resolve it there.
        //
        // Fallback: if module_catch_stack was somehow empty (should not happen in
        // correct code), clone the current module reference as a graceful degradation.
        let handler_mod = handler_module_arc.unwrap_or_else(|| Arc::new(module.clone()));

        // Resolve the handler label using the handler's module.
        let handler_ip = resolve_label(&handler_mod, Label(frame.label))?;
        Ok((handler_ip, handler_mod))
    } else {
        // Uncaught exception: capture a materialised stacktrace onto the
        // exception so the scheduler can build the propagated exit reason
        // (`{Value, Stack}` for error class, per OTP).
        //
        // Capture happens HERE (at the raise site) so the call stack is
        // still live. The exception then bubbles up through any apply_fun
        // re-entries unchanged (the outer dispatch_loop does not re-wrap).
        // The scheduler reads `captured_stack` at exit-propagation time
        // and builds the final exit reason there -- which keeps the wrap
        // idempotent across re-throws.
        //
        // Throw and Exit classes propagate without a stack-wrap, matching
        // OTP: throw / exit reasons are user-controlled and not augmented
        // with the call site.
        if exc.class == dreamvm_error::Class::Error && exc.captured_stack.is_none() {
            // UNCAUGHT path: the trace is for the propagated exit reason and
            // the panic-snapshot mailbox preview. Embed the relative IP into
            // the location slot (`[{ip, N}]`) so a wedge can be grep'd
            // against the module disasm to name the failing opcode. This is
            // the only call site that opts in -- BEAM code that reads a
            // stack trace as a value continues to see OTP-faithful `[]`.
            let stacktrace_term = build_stacktrace_term(
                module,
                process.ip,
                &process.call_stack,
                exc.top_frame_args.as_deref(),
                exc.synthetic_top_frame.as_deref(),
                true,
                exc.top_frame_error_info.as_deref(),
            );
            let mut exc = exc;
            exc.captured_stack = Some(Box::new(stacktrace_term));
            Err(InterpError::Exception(exc))
        } else {
            Err(InterpError::Exception(exc))
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ets::{TableOptions, TableType};
    use dreamvm_ir::{AtomLowerer, DreamModule, Instruction, Label, Operand, Register, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_term::{AtomIndex, FunClosure, Repr, Term};
    use std::collections::HashMap;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Build a fresh atom table for tests.
    fn make_atom_table() -> AtomTable {
        AtomTable::default()
    }

    // -----------------------------------------------------------------------
    // init_get_argument_answer -- pure helper covering dispatch_init's
    // get_argument arm.
    //
    // Tests pin: atom + absent + no init_args -> `error`; non-atom flag
    // -> fall-through (None); the substrate-synthesised `root` /
    // `mode` / `nouser` arms; and the `init_args`-driven path that
    // returns OTP's `{ok, [[Value, ...]]}` shape for command-line flags.
    // -----------------------------------------------------------------------

    #[test]
    fn init_get_argument_returns_error_for_unknown_atom_flag() {
        // `user` is excluded: it has its own synthesised arm that returns
        // `{ok, [["dreamvm_user_io"]]}` rather than `error` when no `-user`
        // flag was passed (directs user_sup at the DREAM io_server).
        let cases = ["peer", "progname", "home", "boot", "made_up_flag"];
        for name in cases {
            let flag = Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap());
            let answer = init_get_argument_answer(&flag, None, None);
            assert_eq!(
                answer,
                Some(Term::atom(erly_symbols::Atom::from_utf8(b"error").unwrap())),
                "init:get_argument({name}) must return Some(atom(error)) when no root"
            );
        }
    }

    #[test]
    fn init_get_argument_falls_through_on_non_atom() {
        // Integer, binary, tuple, list -- none are valid Flag values in
        // OTP, and the dispatch contract is fall-through (None) so the
        // caller takes the autoload + undef path.
        let cases = vec![
            Term::from(42i64),
            Term::binary(b"home".to_vec()),
            Term(Repr::Tuple(vec![Term::atom(
                erly_symbols::Atom::from_utf8(b"user").unwrap(),
            )])),
            Term(Repr::Cons(Box::new((Term::from(1i64), Term(Repr::Nil))))),
            Term(Repr::Nil),
        ];
        for flag in cases {
            assert_eq!(
                init_get_argument_answer(&flag, None, None),
                None,
                "non-atom Flag must fall through to module dispatch (got Some): {flag:?}"
            );
        }
    }

    #[test]
    fn init_get_argument_root_returns_ok_with_charlist_when_root_known() {
        // code:do_start/0:1686 does `{ok,[[Root0]]} = init:get_argument(root)`;
        // the value must be `{ok, [[CharlistRoot]]}` when the scheduler can
        // derive a root from the code path. Surface for iter 31.
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"root").unwrap());
        let answer = init_get_argument_answer(&flag, Some("/opt/otp"), None).expect("Some(...)");

        // Walk the shape: {ok, [[$/, $o, $p, $t, $/, $o, $t, $p]]}.
        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(tuple.len(), 2);
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        // tuple[1] is [[Charlist]] -- two layers of cons.
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        assert_eq!(outer.1, Term(Repr::Nil), "outer list must be one element");
        // outer.0 is the inner [Charlist] -- a one-element list of the
        // charlist. Walk into the inner cons and assert the codepoints.
        let inner_cons = match &outer.0.0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected inner Cons, got {other:?}"),
        };
        assert_eq!(inner_cons.1, Term(Repr::Nil), "inner list must be one elem");
        let mut chars: Vec<char> = Vec::new();
        let mut cur = inner_cons.0;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (h, t) = *cell;
                    let cp = match h.into_repr() {
                        Repr::Int(n) => n,
                        other => panic!("expected Int codepoint, got {other:?}"),
                    };
                    chars.push(char::from_u32(cp as u32).unwrap());
                    cur = t;
                }
                other => panic!("expected charlist Cons or Nil, got {other:?}"),
            }
        }
        let got: String = chars.into_iter().collect();
        assert_eq!(got, "/opt/otp");
    }

    #[test]
    fn init_get_argument_root_returns_error_when_no_root() {
        // Without a derivable root the answer falls back to the OTP "unset"
        // shape (`error`), keeping pre-iter-31 behaviour for callers that
        // ran without a code path.
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"root").unwrap());
        let answer = init_get_argument_answer(&flag, None, None);
        assert_eq!(
            answer,
            Some(Term::atom(erly_symbols::Atom::from_utf8(b"error").unwrap()))
        );
    }

    #[test]
    fn init_get_arguments_returns_mode_only_with_no_root() {
        // Even without a derivable root, `mode -> ["embedded"]` is the
        // canonical v0.5 default and `init:get_argument(mode)` answers
        // `{ok, [["embedded"]]}`; `init:get_arguments/0`'s list MUST
        // include the same key so a caller walking the list sees
        // mode and `get_argument(mode)` doesn't diverge.
        assert!(get_arguments_contains_key(
            init_get_arguments_answer(None, None),
            "mode",
        ));
    }

    #[test]
    fn init_get_arguments_includes_user_dreamvm_user_io_by_default() {
        // When no `-user` flag is passed, the synthesised list MUST include
        // `{user, ["dreamvm_user_io"]}` so user_sup:check_flags/3 picks the
        // `{user, [User]}` arm and calls `dreamvm_user_io:start/0`.
        // Phase A of `docs/process/user-drv-remsh-investigation.md`.
        let answer = init_get_arguments_answer(None, None);
        assert!(
            get_arguments_contains_key(answer.clone(), "user"),
            "get_arguments list must include a {{user, [\"dreamvm_user_io\"]}} entry"
        );
        assert!(
            !get_arguments_contains_key(answer, "nouser"),
            "get_arguments list must NOT include a {{nouser, []}} entry after Phase A"
        );
    }

    #[test]
    fn init_get_arguments_returns_root_and_mode_when_root_known() {
        // The list MUST contain a {root, [Root]} entry when the scheduler
        // has derived a root from the code path AND a {mode, ["embedded"]}
        // entry (parity with init:get_argument/1). We scan for entries by
        // name rather than positional indexing so adding sibling entries
        // does not silently break the test.
        let answer = init_get_arguments_answer(Some("/opt/otp"), None);
        assert!(
            get_arguments_contains_key(answer.clone(), "root"),
            "get_arguments list must include a {{root, [Root]}} entry"
        );
        assert!(
            get_arguments_contains_key(answer, "mode"),
            "get_arguments list must include a {{mode, [\"embedded\"]}} entry"
        );
    }

    // -----------------------------------------------------------------------
    // InitArgs plumbing: command-line flags read back through
    // init:get_argument/1.
    //
    // Pins the OTP shapes:
    // - present single-value: `{ok, [["foo"]]}` for `-progname foo`.
    // - present multi-value: each occurrence is its own inner list.
    // - present boolean: `{ok, [[]]}` (one occurrence, no args).
    // - absent: atom `error` (matches the `-user`-not-passed path that
    //   `peer:supervision_child_spec/0` relies on).
    // -----------------------------------------------------------------------

    #[test]
    fn init_get_argument_returns_value_for_present_cli_flag() {
        let init_args =
            InitArgs::from_pairs(vec![("-progname".to_string(), vec!["foo".to_string()])]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"progname").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");

        // Walk shape `{ok, [["foo"]]}`.
        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(tuple.len(), 2);
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        assert_eq!(outer.1, Term(Repr::Nil), "outer list must be one element");
        let inner = match &outer.0.0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected inner Cons, got {other:?}"),
        };
        assert_eq!(inner.1, Term(Repr::Nil), "inner list must be one element");
        assert_eq!(charlist_to_string(inner.0), "foo");
    }

    #[test]
    fn init_get_argument_returns_error_for_absent_cli_flag() {
        // Operator passed -name node@host but is asked about progname:
        // OTP returns `error` for a completely unrecognised flag.
        let init_args =
            InitArgs::from_pairs(vec![("-name".to_string(), vec!["node@host".to_string()])]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"progname").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args));
        assert_eq!(
            answer,
            Some(Term::atom(erly_symbols::Atom::from_utf8(b"error").unwrap())),
            "init:get_argument(progname) must return atom(error) when no -progname passed"
        );
    }

    // -----------------------------------------------------------------------
    // init:get_argument(user) -- -user flag wins over synthesised default.
    //
    // peer.erl passes `-user peer`; peer:supervision_child_spec/0 calls
    // `init:get_argument(user)` and matches `{ok, [["peer"]]}`. When no
    // `-user` flag is in init_args, the arm falls back to the DREAM default
    // `{ok, [["dreamvm_user_io"]]}` so user_sup:check_flags/3 sees
    // `{user, ["dreamvm_user_io"]}` and calls `dreamvm_user_io:start/0`.
    // Phase A of `docs/process/user-drv-remsh-investigation.md`.
    // -----------------------------------------------------------------------

    #[test]
    fn init_get_argument_user_returns_peer_when_user_flag_is_peer() {
        // peer.erl spawns the child with `-user peer`; supervision_child_spec/0
        // matches `{ok, [["peer"]]}` to decide whether to supervise the node.
        let init_args = InitArgs::from_pairs(vec![("-user".to_string(), vec!["peer".to_string()])]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"user").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");

        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        assert_eq!(outer.1, Term(Repr::Nil), "outer list must be one element");
        let inner = match &outer.0.0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected inner Cons, got {other:?}"),
        };
        assert_eq!(inner.1, Term(Repr::Nil), "inner list must be one element");
        assert_eq!(
            charlist_to_string(inner.0),
            "peer",
            "init:get_argument(user) must return \"peer\" when -user peer is set"
        );
    }

    #[test]
    fn init_get_argument_user_returns_dreamvm_user_io_when_no_user_flag() {
        // When no `-user` flag was passed, the arm synthesises
        // `{ok, [["dreamvm_user_io"]]}` so user_sup:check_flags/3 sees
        // `{user, ["dreamvm_user_io"]}` and calls `dreamvm_user_io:start/0`,
        // registering a lightweight io_server as `user`.
        // Phase A of `docs/process/user-drv-remsh-investigation.md`.
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"user").unwrap());
        let answer = init_get_argument_answer(&flag, None, None).expect("Some(...)");

        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        assert_eq!(outer.1, Term(Repr::Nil), "outer list must be one element");
        let inner = match &outer.0.0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected inner Cons, got {other:?}"),
        };
        assert_eq!(inner.1, Term(Repr::Nil), "inner list must be one element");
        assert_eq!(
            charlist_to_string(inner.0),
            "dreamvm_user_io",
            "init:get_argument(user) must return \"dreamvm_user_io\" when no -user flag is set"
        );
    }

    #[test]
    fn init_get_argument_user_returns_all_occurrences_for_multiple_user_flags() {
        // Multiple `-user` occurrences surface as `{ok, [["m1"], ["m2"]]}`.
        // Each command-line appearance contributes one inner list.
        let init_args = InitArgs::from_pairs(vec![
            ("-user".to_string(), vec!["m1".to_string()]),
            ("-user".to_string(), vec!["m2".to_string()]),
        ]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"user").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");

        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        let mut got: Vec<String> = Vec::new();
        let mut cur = tuple[1].clone();
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    let inner_cons = match head.into_repr() {
                        Repr::Cons(c) => *c,
                        other => panic!("expected inner Cons, got {other:?}"),
                    };
                    got.push(charlist_to_string(inner_cons.0));
                    cur = tail;
                }
                other => panic!("expected list, got {other:?}"),
            }
        }
        assert_eq!(
            got,
            vec!["m1".to_string(), "m2".to_string()],
            "init:get_argument(user) must return all occurrences"
        );
    }

    #[test]
    fn init_get_argument_records_each_occurrence_as_inner_list() {
        // Multiple occurrences of the same flag (-pa lib1 -pa lib2)
        // surface as `{ok, [["lib1"], ["lib2"]]}` -- each command-line
        // appearance contributes one inner list.
        let init_args = InitArgs::from_pairs(vec![
            ("-pa".to_string(), vec!["lib1".to_string()]),
            ("-pa".to_string(), vec!["lib2".to_string()]),
        ]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"pa").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");

        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        // Outer list has two elements; each is a one-element list.
        let mut got: Vec<String> = Vec::new();
        let mut cur = tuple[1].clone();
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    let inner_cons = match head.into_repr() {
                        Repr::Cons(c) => *c,
                        other => panic!("expected inner Cons, got {other:?}"),
                    };
                    got.push(charlist_to_string(inner_cons.0));
                    cur = tail;
                }
                other => panic!("expected proper list, got {other:?}"),
            }
        }
        assert_eq!(got, vec!["lib1".to_string(), "lib2".to_string()]);
    }

    #[test]
    fn init_get_argument_returns_empty_inner_list_for_boolean_cli_flag() {
        // -noshell takes no args; OTP answers `{ok, [[]]}` -- one
        // inner list, empty.
        let init_args = InitArgs::from_pairs(vec![("-noshell".to_string(), Vec::<String>::new())]);
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"noshell").unwrap());
        let answer = init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");

        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        assert_eq!(outer.0, Term(Repr::Nil), "inner list must be empty");
        assert_eq!(outer.1, Term(Repr::Nil), "outer list must be one element");
    }

    #[test]
    fn init_get_arguments_includes_present_cli_flags() {
        // The list-walking caller sees every cli flag plus the synthesised
        // entries (`mode`, `nouser`, `root` when known).
        let init_args =
            InitArgs::from_pairs(vec![("-progname".to_string(), vec!["foo".to_string()])]);
        let answer = init_get_arguments_answer(None, Some(&init_args));
        assert!(
            get_arguments_contains_key(answer.clone(), "progname"),
            "get_arguments must include the cli-passed -progname entry"
        );
        // The synthesised `mode` entry must still be present.
        assert!(
            get_arguments_contains_key(answer, "mode"),
            "get_arguments must still include the synthesised mode entry"
        );
    }

    #[test]
    fn init_get_argument_mode_defaults_to_embedded() {
        // When no -mode is in init_args, `init:get_argument(mode)` answers
        // `{ok, [["embedded"]]}` -- the canonical DREAM default.
        let flag = Term::atom(erly_symbols::Atom::from_utf8(b"mode").unwrap());
        let answer = init_get_argument_answer(&flag, None, None).expect("Some(...)");
        let tuple = match answer.into_repr() {
            Repr::Tuple(elems) => elems,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(
            tuple[0],
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );
        let outer = match &tuple[1].0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected outer Cons, got {other:?}"),
        };
        let inner_cons = match &outer.0.0 {
            Repr::Cons(c) => c.as_ref().clone(),
            other => panic!("expected inner Cons, got {other:?}"),
        };
        let mode = charlist_to_string(inner_cons.0.clone());
        assert_eq!(mode, "embedded");
    }

    #[test]
    fn init_get_argument_mode_reflects_init_args_value() {
        // When `-mode interactive` appears in init_args (from vm.args or
        // trailing erl_flags), `init:get_argument(mode)` answers
        // `{ok, [["interactive"]]}`. Same for `minimal`.
        for mode_str in &["interactive", "minimal"] {
            let init_args =
                InitArgs::from_pairs(vec![("-mode".to_string(), vec![mode_str.to_string()])]);
            let flag = Term::atom(erly_symbols::Atom::from_utf8(b"mode").unwrap());
            let answer =
                init_get_argument_answer(&flag, None, Some(&init_args)).expect("Some(...)");
            let tuple = match answer.into_repr() {
                Repr::Tuple(elems) => elems,
                other => panic!("expected Tuple, got {other:?}"),
            };
            assert_eq!(
                tuple[0],
                Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
            );
            let outer = match &tuple[1].0 {
                Repr::Cons(c) => c.as_ref().clone(),
                other => panic!("expected outer Cons, got {other:?}"),
            };
            let inner_cons = match &outer.0.0 {
                Repr::Cons(c) => c.as_ref().clone(),
                other => panic!("expected inner Cons, got {other:?}"),
            };
            let got = charlist_to_string(inner_cons.0.clone());
            assert_eq!(got, *mode_str, "-mode {mode_str} must be reflected back");
        }
    }

    #[test]
    fn init_get_arguments_mode_reflects_init_args_value() {
        // init:get_arguments/0 must return the operator-supplied mode, not
        // always "embedded". Parity with init:get_argument/1.
        let init_args =
            InitArgs::from_pairs(vec![("-mode".to_string(), vec!["interactive".to_string()])]);
        let list = init_get_arguments_answer(None, Some(&init_args));
        // Walk the list and find the {mode, ...} entry.
        let mut found_mode: Option<String> = None;
        let mut cur = list;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    if let Repr::Tuple(elems) = &head.0
                        && elems.len() == 2
                        && let Repr::Atom(a) = &elems[0].0
                        && a.atom().as_str() == "mode"
                    {
                        // Value is a singleton list containing a charlist.
                        let val_list = elems[1].clone();
                        if let Repr::Cons(outer) = val_list.into_repr() {
                            let charlist = outer.0.clone();
                            found_mode = Some(charlist_to_string(charlist));
                        }
                    }
                    cur = tail;
                }
                other => panic!("get_arguments must be a proper list, got {other:?}"),
            }
        }
        assert_eq!(
            found_mode.as_deref(),
            Some("interactive"),
            "get_arguments must return the operator-supplied -mode value"
        );
    }

    // -----------------------------------------------------------------------
    // net_kernel:longnames/0 -- dispatch_net_kernel unit tests.
    //
    // OTP semantics:
    //   -name  present -> true
    //   -sname present -> false
    //   neither        -> ignored
    // -----------------------------------------------------------------------

    fn atom_str(t: &Term) -> &str {
        match &t.0 {
            Repr::Atom(a) => a.atom().as_str(),
            other => panic!("expected Atom, got {other:?}"),
        }
    }

    #[test]
    fn net_kernel_longnames_returns_true_when_name_flag_present() {
        // -name foo@host.example.com -> long names.
        let init_args = InitArgs::from_pairs(vec![(
            "-name".to_string(),
            vec!["foo@host.example.com".to_string()],
        )]);
        let result = dispatch_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
        assert_eq!(atom_str(&result), "true");
    }

    #[test]
    fn net_kernel_longnames_returns_false_when_sname_flag_present() {
        // -sname foo -> short names.
        let init_args = InitArgs::from_pairs(vec![("-sname".to_string(), vec!["foo".to_string()])]);
        let result = dispatch_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
        assert_eq!(atom_str(&result), "false");
    }

    #[test]
    fn net_kernel_longnames_returns_ignored_when_neither_flag_present() {
        // No -name/-sname: non-distributed node.
        let init_args = InitArgs::new();
        let result = dispatch_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
        assert_eq!(atom_str(&result), "ignored");
    }

    #[test]
    fn net_kernel_longnames_returns_ignored_when_no_init_args() {
        // None init_args (unit-test paths with no CLI context).
        let result = dispatch_net_kernel("longnames", 0, None).expect("Some(...)");
        assert_eq!(atom_str(&result), "ignored");
    }

    #[test]
    fn net_kernel_unknown_function_falls_through() {
        // Unrecognised function names return None so autoload + undef fires.
        let init_args = InitArgs::new();
        let result = dispatch_net_kernel("get_state", 0, Some(&init_args));
        assert!(
            result.is_none(),
            "unrecognised net_kernel call must fall through"
        );
    }

    // init:stop/{0,1} + init:reboot/0 intercept -- dispatch_init unit tests.
    //
    // These call `dispatch_init` (the private module-level function) directly by
    // constructing a minimal `ProcessImpl` with the required args in x_regs and a
    // `ProcessBifCtx` whose `halt_request` slot we inspect after the call.
    //
    // Return type: `(Option<Result<Term, Exception>>, Option<i32>)`.
    //   - `Some(Ok(term))` = intercepted, returned term.
    //   - `Some(Err(exc))` = intercepted, raised exception (e.g. badarg).
    //   - `None` = not intercepted (fell through).
    //   - `Option<i32>` = halt code set during the call (None = not set).

    fn call_dispatch_init_with_halt(
        func_name: &str,
        args: &[Term],
    ) -> (Option<Result<Term, Exception>>, Option<i32>) {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let arity = args.len() as u32;
        let atom_table = std::sync::Arc::new(make_atom_table());

        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);

        let process_bif_table = ProcessBifTable::new();
        let init_args = InitArgs::new();

        let mut process = Process::new(caller_pid);
        // Write args into x_regs so dispatch_init reads them.
        for (i, a) in args.iter().enumerate() {
            process.x_regs[i] = a.clone();
        }

        let mut halt: Option<i32> = None;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.init_args = Some(&init_args);
        ctx.halt_request = Some(&mut halt);

        let result = dispatch_init(&mut process, &mut ctx, func_name, arity);
        (result, halt)
    }

    fn is_ok_atom(t: &Term) -> bool {
        matches!(&t.0, Repr::Atom(a) if a.atom().as_str() == "ok")
    }

    fn is_badarg(exc: &Exception) -> bool {
        matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "badarg")
    }

    #[test]
    fn init_stop_0_sets_halt_code_zero_and_returns_ok() {
        let (result, halt) = call_dispatch_init_with_halt("stop", &[]);
        assert!(
            matches!(result, Some(Ok(ref t)) if is_ok_atom(t)),
            "init:stop/0 must return ok, got {result:?}"
        );
        assert_eq!(halt, Some(0), "init:stop/0 must set halt code 0");
    }

    #[test]
    fn init_stop_1_integer_sets_halt_code_and_returns_ok() {
        let (result, halt) = call_dispatch_init_with_halt("stop", &[Term(Repr::Int(42))]);
        assert!(
            matches!(result, Some(Ok(ref t)) if is_ok_atom(t)),
            "init:stop/1 integer must return ok, got {result:?}"
        );
        assert_eq!(
            halt,
            Some(42),
            "init:stop/1 must set halt code to the supplied integer"
        );
    }

    #[test]
    fn init_stop_1_zero_is_clean_exit() {
        let (result, halt) = call_dispatch_init_with_halt("stop", &[Term(Repr::Int(0))]);
        assert!(matches!(result, Some(Ok(_))), "init:stop(0) must return ok");
        assert_eq!(halt, Some(0), "init:stop(0) halt code = 0");
    }

    // OTP: init:stop(atom) -> badarg.
    // OTP source: init.erl stop/1 -- only integer and list are accepted;
    // the catch-all clause raises erlang:error(badarg).
    #[test]
    fn init_stop_1_atom_status_raises_badarg() {
        let status = Term::atom(erly_symbols::Atom::from_utf8(b"shutdown").unwrap());
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Err(ref exc)) if is_badarg(exc)),
            "init:stop/1 atom must raise badarg (OTP: only integer or bytelist accepted), got {result:?}"
        );
        assert_eq!(halt, None, "init:stop/1 badarg must not set a halt code");
    }

    // OTP: init:stop("reason") with a valid bytelist (all bytes 0..=255) ->
    // halt(Status) -> ERTS_DUMP_EXIT -> exit(1).
    // DREAM logs the slogan to stderr and exits with code 1 (matching ERTS).
    // OTP source: init.erl stop/1, is_bytelist/1; bif.c:4376 ERTS_DUMP_EXIT;
    // erl_init.c:2738 ERTS_EXIT_AFTER_DUMP(1).
    #[test]
    fn init_stop_1_bytelist_status_exits_one_and_returns_ok() {
        // Build a bytelist: "stop reason" -- all chars are ASCII (bytes 0..=127).
        let mut status = Term(Repr::Nil);
        for b in b"stop reason".iter().rev() {
            status = Term(Repr::Cons(Box::new((Term(Repr::Int(*b as i64)), status))));
        }
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Ok(ref t)) if is_ok_atom(t)),
            "init:stop/1 bytelist must return ok, got {result:?}"
        );
        assert_eq!(
            halt,
            Some(1),
            "init:stop/1 bytelist must set halt code 1 (mirrors ERTS_DUMP_EXIT)"
        );
    }

    // OTP: init:stop("reason") with bytes all 0..=255 (latin-1 high byte) ->
    // valid bytelist; same as above.
    #[test]
    fn init_stop_1_bytelist_high_latin1_exits_one() {
        // Build a list with byte value 200 (valid latin-1, 0..=255).
        let status = Term(Repr::Cons(Box::new((
            Term(Repr::Int(200)),
            Term(Repr::Nil),
        ))));
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Ok(ref t)) if is_ok_atom(t)),
            "init:stop/1 latin-1 bytelist must return ok"
        );
        assert_eq!(halt, Some(1), "halt code must be 1 for bytelist");
    }

    // OTP: init:stop(List) where List contains a codepoint > 255 -> badarg.
    // OTP source: init.erl is_bytelist/1 -- `B >= 0, B < 256` guard.
    #[test]
    fn init_stop_1_charlist_with_high_codepoint_raises_badarg() {
        // Unicode snowflake U+2603 (codepoint 9731 > 255) is not a valid bytelist.
        let status = Term(Repr::Cons(Box::new((
            Term(Repr::Int(0x2603)),
            Term(Repr::Nil),
        ))));
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Err(ref exc)) if is_badarg(exc)),
            "init:stop/1 with codepoint > 255 must raise badarg, got {result:?}"
        );
        assert_eq!(halt, None, "init:stop/1 badarg must not set a halt code");
    }

    // OTP: init:stop(<<"binary">>) -> badarg (binary is not a list or integer).
    // OTP source: init.erl stop/1 catch-all.
    #[test]
    fn init_stop_1_binary_status_raises_badarg() {
        let status = Term(Repr::Binary(b"binary reason".to_vec()));
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Err(ref exc)) if is_badarg(exc)),
            "init:stop/1 binary must raise badarg (OTP: only integer or bytelist accepted), got {result:?}"
        );
        assert_eq!(halt, None, "init:stop/1 badarg must not set a halt code");
    }

    // OTP: init:stop({error, reason}) -> badarg (tuple is not a list or integer).
    // OTP source: init.erl stop/1 catch-all.
    #[test]
    fn init_stop_1_tuple_status_raises_badarg() {
        let error_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error").unwrap());
        let reason_atom = Term::atom(erly_symbols::Atom::from_utf8(b"reason").unwrap());
        let status = Term(Repr::Tuple(vec![error_atom, reason_atom]));
        let (result, halt) = call_dispatch_init_with_halt("stop", &[status]);
        assert!(
            matches!(result, Some(Err(ref exc)) if is_badarg(exc)),
            "init:stop/1 tuple must raise badarg (OTP: only integer or bytelist accepted), got {result:?}"
        );
        assert_eq!(halt, None, "init:stop/1 badarg must not set a halt code");
    }

    #[test]
    fn init_reboot_sets_halt_code_minus_one_and_returns_ok() {
        let (result, halt) = call_dispatch_init_with_halt("reboot", &[]);
        assert!(
            matches!(result, Some(Ok(ref t)) if is_ok_atom(t)),
            "init:reboot/0 must return ok, got {result:?}"
        );
        assert_eq!(halt, Some(-1), "init:reboot/0 must set halt sentinel -1");
    }

    // init:script_id/0 -- CT startup unblock (B2).
    //
    // Verifies that `dispatch_init` intercepts `script_id/0` and returns
    // `{dream, "29"}`, matching the `{_, OtpRelease}` shape that
    // `test_server:init_target_info/0` pattern-matches on.
    //
    // OTP source: `erts/preloaded/src/init.erl:400-403` (script_id/0 spec).
    // Boot script shape: `{script, {"Erlang/OTP", "29"}, [...]}` from
    // `erts/preloaded/src/init.erl:1292`.
    #[test]
    fn init_script_id_returns_two_tuple_with_otp_release_charlist() {
        let (result, _halt) = call_dispatch_init_with_halt("script_id", &[]);
        let Some(Ok(term)) = result else {
            panic!("init:script_id/0 must be intercepted and return Ok, got {result:?}");
        };
        let Repr::Tuple(elems) = &term.0 else {
            panic!("init:script_id/0 must return a 2-tuple, got {term:?}");
        };
        assert_eq!(
            elems.len(),
            2,
            "init:script_id/0 must return a 2-element tuple"
        );
        // First element: an atom (the script name -- DREAM uses `dream`).
        assert!(
            matches!(&elems[0].0, Repr::Atom(_)),
            "init:script_id/0 first element must be an atom, got {:?}",
            elems[0]
        );
        // Second element: a charlist containing the OTP release string.
        let release = charlist_to_string(elems[1].clone());
        assert!(
            !release.is_empty(),
            "init:script_id/0 OTP release charlist must be non-empty"
        );
        assert_eq!(
            release, "29",
            "init:script_id/0 OTP release must be \"29\" (pinned OTP 29.0.1)"
        );
    }

    fn charlist_to_string(term: Term) -> String {
        let mut chars: Vec<char> = Vec::new();
        let mut cur = term;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (h, t) = *cell;
                    let cp = match h.into_repr() {
                        Repr::Int(n) => n,
                        other => panic!("expected Int codepoint, got {other:?}"),
                    };
                    chars.push(char::from_u32(cp as u32).unwrap());
                    cur = t;
                }
                other => panic!("expected charlist Cons or Nil, got {other:?}"),
            }
        }
        chars.into_iter().collect()
    }

    // -----------------------------------------------------------------------
    // init:get_plain_arguments/0 -- dispatch_init unit tests.
    //
    // OTP contract (`erts/preloaded/src/init.erl:344-347`):
    //   - Returns `[]` when no `-extra` flag was given.
    //   - Returns a list of charlists (strings) when `-extra` was present.
    //
    // The intercept reads `InitArgs::plain_arguments` and builds
    // `[[char()]]`. The `call_dispatch_init_with_init_args` helper below
    // mirrors `call_dispatch_init_with_halt` but accepts an explicit
    // `InitArgs` so tests can supply different plain_args.
    // -----------------------------------------------------------------------

    fn call_dispatch_init_with_init_args(
        func_name: &str,
        init_args: &InitArgs,
    ) -> Option<Result<Term, Exception>> {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let arity = 0u32;
        let atom_table = std::sync::Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);
        let process_bif_table = ProcessBifTable::new();
        let mut process = Process::new(caller_pid);
        let mut halt: Option<i32> = None;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.init_args = Some(init_args);
        ctx.halt_request = Some(&mut halt);

        dispatch_init(&mut process, &mut ctx, func_name, arity)
    }

    /// Walk a `[[char()]]` Term and convert to a `Vec<String>`.
    fn plain_args_list_to_vec(term: Term) -> Vec<String> {
        let mut result = Vec::new();
        let mut cur = term;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    result.push(charlist_to_string(head));
                    cur = tail;
                }
                other => panic!("expected proper list, got {other:?}"),
            }
        }
        result
    }

    #[test]
    fn get_plain_arguments_returns_empty_list_when_no_extra_flag() {
        // OTP: when `-extra` was not given, `init:get_plain_arguments/0`
        // returns `[]` (the empty plain-args accumulator from `parse_boot_args`).
        let init_args = InitArgs::new();
        let result =
            call_dispatch_init_with_init_args("get_plain_arguments", &init_args).expect("Some");
        let term = result.expect("Ok(term)");
        assert!(
            matches!(term.0, Repr::Nil),
            "get_plain_arguments/0 must return [] when no -extra was given, got {term:?}"
        );
    }

    #[test]
    fn get_plain_arguments_returns_charlist_list_for_single_extra_token() {
        // `-extra /path/to/script.escript` -> ["/path/to/script.escript"]
        // This is the minimal escript case: escript:start/1 takes the first
        // element as the script file path.
        let init_args =
            InitArgs::new().with_plain_arguments(vec!["/path/to/script.escript".to_string()]);
        let result =
            call_dispatch_init_with_init_args("get_plain_arguments", &init_args).expect("Some");
        let term = result.expect("Ok(term)");
        let strings = plain_args_list_to_vec(term);
        assert_eq!(
            strings,
            vec!["/path/to/script.escript"],
            "single -extra token must be returned as a one-element list of charlists"
        );
    }

    #[test]
    fn get_plain_arguments_returns_all_extra_tokens_in_order() {
        // `-extra /path/to/script.escript arg1 arg2` ->
        //   ["/path/to/script.escript", "arg1", "arg2"]
        // escript:start/1 splits [File | Args] from this list.
        let init_args = InitArgs::new().with_plain_arguments(vec![
            "/path/to/script.escript".to_string(),
            "arg1".to_string(),
            "arg2".to_string(),
        ]);
        let result =
            call_dispatch_init_with_init_args("get_plain_arguments", &init_args).expect("Some");
        let term = result.expect("Ok(term)");
        let strings = plain_args_list_to_vec(term);
        assert_eq!(
            strings,
            vec!["/path/to/script.escript", "arg1", "arg2"],
            "multiple -extra tokens must be returned in source order"
        );
    }

    #[test]
    fn get_plain_arguments_returns_empty_list_when_none_init_args() {
        // When init_args is None (unit-test paths with no CLI context),
        // the intercept must return [] rather than panicking -- the same
        // empty list OTP returns when -extra was absent.
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let atom_table = std::sync::Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);
        let process_bif_table = ProcessBifTable::new();
        let mut process = Process::new(caller_pid);
        let mut halt: Option<i32> = None;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.init_args = None; // explicitly None
        ctx.halt_request = Some(&mut halt);

        let result = dispatch_init(&mut process, &mut ctx, "get_plain_arguments", 0).expect("Some");
        let term = result.expect("Ok(term)");
        assert!(
            matches!(term.0, Repr::Nil),
            "get_plain_arguments/0 must return [] when init_args is None, got {term:?}"
        );
    }

    fn get_arguments_contains_key(answer: Term, key: &str) -> bool {
        let mut cur = answer;
        loop {
            match cur.into_repr() {
                Repr::Nil => return false,
                Repr::Cons(cell) => {
                    let (head, tail) = *cell;
                    if let Repr::Tuple(elems) = &head.0
                        && elems.len() == 2
                        && let Repr::Atom(a) = &elems[0].0
                        && a.atom().as_str() == key
                    {
                        return true;
                    }
                    cur = tail;
                }
                other => panic!("get_arguments must be a proper list, got {other:?}"),
            }
        }
    }

    // -----------------------------------------------------------------------
    // derive_otp_root_from_code_path -- the OTP-layout root detector. Pins
    // that `-pa` overrides which do NOT match the OTP layout are skipped
    // rather than fed back as a wrong root (the iter-31 regression risk).
    // -----------------------------------------------------------------------

    #[test]
    fn derive_otp_root_handles_otp_layout() {
        use dreamvm_code_server::CodePath;
        use std::path::PathBuf;
        let cp = CodePath::from_dirs(vec![PathBuf::from("/opt/otp/lib/kernel-10.5/ebin")]);
        assert_eq!(
            derive_otp_root_from_code_path(&cp).as_deref(),
            Some("/opt/otp")
        );
    }

    #[test]
    fn derive_otp_root_skips_non_otp_first_entry() {
        // A `-pa /tmp/myapp/ebin` prepend would derive `/tmp` under the
        // first-entry-only sample. The robust path skips the non-OTP entry
        // and picks the first OTP-layout one further in the path.
        use dreamvm_code_server::CodePath;
        use std::path::PathBuf;
        let cp = CodePath::from_dirs(vec![
            PathBuf::from("/tmp/myapp/ebin"),
            PathBuf::from("/opt/otp/lib/kernel-10.5/ebin"),
        ]);
        assert_eq!(
            derive_otp_root_from_code_path(&cp).as_deref(),
            Some("/opt/otp")
        );
    }

    #[test]
    fn derive_otp_root_returns_none_for_empty_path() {
        use dreamvm_code_server::CodePath;
        let cp = CodePath::new();
        assert_eq!(derive_otp_root_from_code_path(&cp), None);
    }

    #[test]
    fn derive_otp_root_returns_none_when_no_lib_layout() {
        // No entry has `lib` as the great-grandparent's filename.
        use dreamvm_code_server::CodePath;
        use std::path::PathBuf;
        let cp = CodePath::from_dirs(vec![
            PathBuf::from("/tmp/foo/ebin"),
            PathBuf::from("/home/user/proj/ebin"),
        ]);
        assert_eq!(derive_otp_root_from_code_path(&cp), None);
    }

    // -----------------------------------------------------------------------
    // module_info_answer -- pure helper covering get_module_info/{1,2}'s
    // answer-shape logic (the dispatcher wrapper does only the lookup).
    //
    // Pins:
    // - /1 returns the OTP-ordered proplist.
    // - /2 returns the per-key value.
    // - exports vs functions are distinct: exports is the ExpT subset,
    //   functions is everything in DreamModule.functions.
    // - md5 comes through as the 16-byte binary.
    // - attributes is the lowered Attr term when set; [] when None.
    // - unknown Key on /2 raises badarg.
    // - Key must be an atom; non-atom Key raises badarg.
    // -----------------------------------------------------------------------

    fn make_module_for_info(atom_table: &AtomTable) -> (DreamModule, erly_symbols::Atom) {
        use dreamvm_ir::{FunctionIr, ModuleMetadata};
        use erly_symbols::Atom as Sym;

        let module_atom = Sym::from_utf8(b"test_mod").unwrap();
        let module_idx = atom_table.intern("test_mod").unwrap();
        let f_idx = atom_table.intern("public_fun").unwrap();
        let g_idx = atom_table.intern("private_fun").unwrap();

        // Two functions, only `public_fun/0` exported.
        let functions = vec![
            FunctionIr {
                name: f_idx.clone(),
                arity: 0,
                entry: Label(1),
            },
            FunctionIr {
                name: g_idx,
                arity: 2,
                entry: Label(2),
            },
        ];
        let exports = vec![(f_idx, 0u32)];

        // Attributes: [{vsn, [1]}] -- a typical OTP attribute shape.
        let vsn_atom = Term::atom(Sym::from_utf8(b"vsn").unwrap());
        let vsn_list = Term(Repr::Cons(Box::new((Term::from(1i64), Term(Repr::Nil)))));
        let attributes = Some(Term(Repr::Cons(Box::new((
            Term(Repr::Tuple(vec![vsn_atom, vsn_list])),
            Term(Repr::Nil),
        )))));

        let metadata = ModuleMetadata {
            exports,
            attributes,
            compile: None,
            md5: [0xAB; 16],
        };

        let module = DreamModule {
            name: module_idx,
            functions,
            instructions: vec![],
            label_offsets: HashMap::new(),
            metadata,
        };
        (module, module_atom)
    }

    #[test]
    fn module_info_returns_full_proplist_on_arity_1() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let result =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 1, None)
                .unwrap();
        // /1 returns a proper list; flatten and check each pair's key.
        let mut keys: Vec<String> = Vec::new();
        let mut cur = &result;
        while let Repr::Cons(cell) = &cur.0 {
            if let Repr::Tuple(elems) = &cell.0.0
                && let Repr::Atom(a) = &elems[0].0
            {
                keys.push(a.atom().as_str().to_string());
            }
            cur = &cell.1;
        }
        assert_eq!(
            keys,
            vec![
                "module",
                "exports",
                "attributes",
                "compile",
                "native",
                "md5"
            ],
            "OTP canonical key order must be preserved"
        );
    }

    #[test]
    fn module_info_exports_lists_only_exported_functions() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::atom(erly_symbols::Atom::from_utf8(b"exports").unwrap());
        let result =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap();
        // Expect a single {public_fun, 0} pair.
        let Repr::Cons(cell) = &result.0 else {
            panic!("exports must be a non-empty list, got {result:?}");
        };
        let Repr::Tuple(elems) = &cell.0.0 else {
            panic!("exports head must be a tuple");
        };
        let Repr::Atom(name) = &elems[0].0 else {
            panic!("exports tuple's first must be an atom");
        };
        assert_eq!(name.atom().as_str(), "public_fun");
        assert!(matches!(cell.1.0, Repr::Nil), "exports list has one entry");
    }

    #[test]
    fn module_info_functions_lists_all_functions() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::atom(erly_symbols::Atom::from_utf8(b"functions").unwrap());
        let result =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap();
        // Both public_fun and private_fun must appear.
        let mut names: Vec<String> = Vec::new();
        let mut cur = &result;
        while let Repr::Cons(cell) = &cur.0 {
            if let Repr::Tuple(elems) = &cell.0.0
                && let Repr::Atom(a) = &elems[0].0
            {
                names.push(a.atom().as_str().to_string());
            }
            cur = &cell.1;
        }
        assert_eq!(names, vec!["public_fun", "private_fun"]);
    }

    #[test]
    fn module_info_md5_returns_binary() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::atom(erly_symbols::Atom::from_utf8(b"md5").unwrap());
        let result =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap();
        assert_eq!(result, Term::binary(vec![0xAB; 16]));
    }

    #[test]
    fn module_info_attributes_returns_lowered_term() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::atom(erly_symbols::Atom::from_utf8(b"attributes").unwrap());
        let result =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap();
        // The lowered attributes term: [{vsn, [1]}].
        assert!(matches!(result.0, Repr::Cons(_)));
    }

    #[test]
    fn module_info_unknown_key_raises_badarg() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::atom(erly_symbols::Atom::from_utf8(b"made_up_key").unwrap());
        let err =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap_err();
        assert_eq!(err.class, dreamvm_error::Class::Error);
    }

    #[test]
    fn module_info_non_atom_key_raises_badarg() {
        let atom_table = make_atom_table();
        let (module, module_atom) = make_module_for_info(&atom_table);

        let key = Term::from(42i64);
        let err =
            dispatch::runtime_module_info::module_info_answer(&module_atom, &module, 2, Some(&key))
                .unwrap_err();
        assert_eq!(err.class, dreamvm_error::Class::Error);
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
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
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
        // After Allocate grows y_top by 1 and Move writes Y(0),
        // the live slot at y_stack[y_top - 1] holds 7.
        let y_top = process.y_top;
        assert!(y_top >= 1, "y_top must be at least 1 after Allocate");
        assert_eq!(process.y_stack[y_top - 1], Term::from(7i64));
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
        // y_top must be zero (no logically live slots) after a balanced
        // Allocate/Deallocate.  y_stack.len() may be non-zero (latent data).
        assert_eq!(process.y_top, 0);
    }

    // Regression: y_stack watermark preserves Y-slots across inner-catch shrink.
    //
    // Scenario:
    //   Outer catch at y_top=3.  Y(2) holds 42 (data, NOT the sentinel).
    //   Inner catch also at y_top=3.
    //   First raise fires the INNER handler; handler deallocates 2 slots
    //   (y_top=1 -- below the outer catch's recorded depth of 3).
    //   Second raise fires the OUTER handler; raise_exception restores y_top=3.
    //   The outer handler reads Y(2) which should be 42, not NIL.
    //
    // Without the y_top watermark fix, Deallocate would truncate y_stack to
    // length 1, discarding the data at y_stack[0] (Y(2) at depth 3).  The
    // outer catch's defensive resize would then pad with NIL, and Y(2) = NIL.
    #[test]
    fn y_stack_watermark_preserves_slots_across_inner_catch_shrink() {
        let _atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let error_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("error atom"));
        let reason1 =
            Term::atom(erly_symbols::Atom::from_utf8(b"inner_err").expect("inner_err atom"));
        let reason2 =
            Term::atom(erly_symbols::Atom::from_utf8(b"outer_err").expect("outer_err atom"));

        // Instruction layout:
        //  ip 0:  Allocate{3, 0}                    -- y_top = 3
        //  ip 1:  Move{Literal(42), Y(2)}           -- y_stack[0] = 42 (data slot)
        //  ip 2:  Catch{y:0, fail:Label(20)}        -- outer catch; Y(0) = sentinel
        //  ip 3:  Catch{y:1, fail:Label(10)}        -- inner catch; Y(1) = sentinel
        //  ip 4:  Move{Literal(error_atom), X(0)}
        //  ip 5:  Move{Literal(reason1), X(1)}
        //  ip 6:  Move{Literal(Nil), X(2)}
        //  ip 7:  RawRaise                          -- inner catch fires
        //  ip 8:  Return                            -- unreachable (keeps ip-sequence valid)
        //  ip 9:  Label{10}                         -- inner handler entry
        //  ip 10: TryCase{y:1}                      -- pops inner frame; X[0]=class
        //  ip 11: Deallocate{2}                     -- y_top: 3->1; y_stack[0]=42 is latent above watermark
        //  ip 12: Move{Literal(error_atom), X(0)}
        //  ip 13: Move{Literal(reason2), X(1)}
        //  ip 14: Move{Literal(Nil), X(2)}
        //  ip 15: RawRaise                          -- outer catch fires; raise_exception restores y_top=3
        //  ip 16: Return                            -- unreachable
        //  ip 17: Label{20}                         -- outer handler entry
        //  ip 18: TryCase{y:0}                      -- pops outer frame; X[0]=class
        //  ip 19: Move{Register(Y(2)), X(0)}        -- load preserved 42 as return value
        //  ip 20: Return
        let module = minimal_module(vec![
            // ip 0
            Instruction::Allocate {
                stack_need: 3,
                live: 0,
            },
            // ip 1
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::Y(2),
            },
            // ip 2 -- outer catch (handler = label 20)
            Instruction::Catch {
                y: 0,
                fail: Label(20),
            },
            // ip 3 -- inner catch (handler = label 10)
            Instruction::Catch {
                y: 1,
                fail: Label(10),
            },
            // ip 4..7 -- raise inner exception
            Instruction::Move {
                src: Operand::Literal(error_atom.clone()),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(reason1.clone()),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Literal(Term(Repr::Nil)),
                dst: Register::X(2),
            },
            Instruction::RawRaise, // ip 7
            Instruction::Return,   // ip 8: unreachable; present to keep sequence well-formed
            // ip 9: inner handler
            Instruction::Label { n: 10 },
            Instruction::TryCase { y: 1 },    // ip 10
            Instruction::Deallocate { n: 2 }, // ip 11: y_top = 1
            // ip 12..15 -- raise outer exception
            Instruction::Move {
                src: Operand::Literal(error_atom.clone()),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(reason2.clone()),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Literal(Term(Repr::Nil)),
                dst: Register::X(2),
            },
            Instruction::RawRaise, // ip 15
            Instruction::Return,   // ip 16: unreachable
            // ip 17: outer handler
            Instruction::Label { n: 20 },
            Instruction::TryCase { y: 0 }, // ip 18
            Instruction::Move {
                src: Operand::Register(Register::Y(2)),
                dst: Register::X(0),
            }, // ip 19: load preserved 42
            Instruction::Return,           // ip 20
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term(Repr::Nil);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(
            result,
            Term::from(42i64),
            "outer catch must see Y(2)=42, not NIL: \
             y_stack watermark must preserve slots across inner-catch shrink"
        );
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
            "Process::new must initialise fcalls to SLOT_BUDGET"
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

        let result = Dispatcher::new(&mut process, &module, &bif_table, None)
            .with_preemptible(false)
            .run()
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
    /// `Dispatcher::run` consumes it at slot entry via `process.exception.take()`
    /// before executing any instruction. This test verifies the basic store path
    /// without a running dispatcher.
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

    /// `Dispatcher::run` drains a pending exception at slot entry.
    ///
    /// This pins the consume path introduced when the stale "populated but never
    /// consumed" comment was fixed. The scheduler's `resume_completed_traps` stores
    /// an exception on `process.exception` when a trap future resolves with Err;
    /// the next slot must raise it through the normal exception path.
    ///
    /// With no catch frame, an uncaught exception propagates out of `run()` as
    /// `InterpError::Exception`. The `Return` instruction at ip=0 is never reached.
    #[test]
    fn dispatcher_drains_pending_exception_at_slot_entry() {
        let bif_table = BifTable::new();
        // A module whose only instruction is Return. With a pending exception
        // stashed on the process, Dispatcher::run must never execute Return --
        // it should raise the exception before the instruction loop.
        let module = minimal_module(vec![Instruction::Return]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(42i64);
        // Simulate what resume_completed_traps does when a trap future resolves Err.
        process.set_exception(Exception::badarg_no_interner());
        let result = Dispatcher::new(&mut process, &module, &bif_table, None).run();
        // The exception must surface as InterpError::Exception (uncaught).
        assert!(
            matches!(result, Err(InterpError::Exception(_))),
            "slot-entry exception drain must propagate as InterpError::Exception; got: {:?}",
            result
        );
        // The field must have been taken (not left populated).
        assert!(
            process.exception.is_none(),
            "exception field must be None after Dispatcher::run consumes it"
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

        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );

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

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        )
        .expect("dispatch_loop must succeed");

        // The result must be a Pid equal to the caller's Pid.
        assert!(
            matches!(&result.0, Repr::Pid(p) if p == &caller_pid),
            "dispatch_loop ProcessBifTable fallback for erlang:self/0 must return the caller Pid; \
             got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // D.7: backtrace depth cap.
    //
    // build_stacktrace_term caps the number of emitted frames. OTP's default
    // backtrace depth (erts_backtrace_depth, initialised to DEFAULT_BACKTRACE_SIZE
    // in erl_init.c:805) is 8 -- error.h:207 `#define DEFAULT_BACKTRACE_SIZE 8`.
    // Empirically confirmed against the mise-pinned OTP 28.3: a deep `error`
    // raise yields exactly 8 stacktrace frames, and
    // `erlang:system_flag(backtrace_depth, _)` reports a previous value of 8.
    //
    // The task brief suggested OTP's default is 7; OTP source and a live OTP
    // run both say 8, so DREAM keeps 8 to preserve BEAM-compat (a cap of 7
    // would *introduce* a divergence). This test pins the OTP-matched cap.
    // -----------------------------------------------------------------------

    #[test]
    fn build_stacktrace_term_caps_at_otp_default_depth() {
        use dreamvm_ir::FunctionIr;
        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("deep_mod").unwrap();
        let fn_name = atom_table.intern("f").unwrap();

        // One function at offset 0 so function_at_ip resolves for every frame.
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            label_offsets,
        );

        // A call stack far deeper than the cap. Each frame resolves to f/0.
        let call_stack: Vec<ReturnFrame> = (0..50)
            .map(|_| ReturnFrame {
                return_ip: 0,
                return_module: None,
                caller_y_top: 0, // stacktrace-only -- y_top restore not used here
            })
            .collect();

        let trace = build_stacktrace_term(&module, 0, &call_stack, None, None, false, None);

        // Count list elements.
        let mut count = 0usize;
        let mut cur = &trace;
        loop {
            match &cur.0 {
                Repr::Nil => break,
                Repr::Cons(pair) => {
                    count += 1;
                    cur = &pair.1;
                }
                other => panic!("malformed stacktrace list tail: {other:?}"),
            }
        }
        assert_eq!(
            count,
            dreamvm_error::DEFAULT_BACKTRACE_SIZE,
            "stacktrace must be capped at OTP's default backtrace depth (8)"
        );
        assert_eq!(
            dreamvm_error::DEFAULT_BACKTRACE_SIZE,
            8,
            "OTP DEFAULT_BACKTRACE_SIZE is 8 (error.h:207); verified live on OTP 28.3"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:error/2 (#66-F): the Args argument replaces the arity of the
    // top stacktrace frame.
    //
    // OTP `build_stacktrace` (beam_common.c:1247-1252) calls
    // `get_args_from_exc` when `EXF_ARGLIST` is set, so the innermost frame
    // becomes `{M, F, ArgsList, Loc}` instead of `{M, F, Arity, Loc}`.
    // `save_stacktrace` (beam_common.c:477-494) splits the `{Reason, Args}`
    // fvalue: Reason stays the caught value, Args becomes the top frame's
    // arglist. Deeper frames keep their arity.
    // -----------------------------------------------------------------------

    #[test]
    fn build_stacktrace_term_uses_error_2_args_for_top_frame() {
        use dreamvm_ir::FunctionIr;
        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("err2_mod").unwrap();
        let fn_name = atom_table.intern("f").unwrap();

        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 2,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            label_offsets,
        );

        // One caller frame so we have a deeper frame to compare against.
        let call_stack = vec![ReturnFrame {
            return_ip: 0,
            return_module: None,
            caller_y_top: 0, // stacktrace-only -- y_top restore not used here
        }];

        // error(my_reason, [1, 2]) -- the Args list for the top frame.
        let args_list = Term(Repr::Cons(Box::new((
            Term::from(1i64),
            Term(Repr::Cons(Box::new((Term::from(2i64), Term(Repr::Nil))))),
        ))));

        let trace =
            build_stacktrace_term(&module, 0, &call_stack, Some(&args_list), None, false, None);

        // Innermost (head) frame must carry the Args LIST as its 3rd element,
        // not the integer arity 2.
        let head = match &trace.0 {
            Repr::Cons(pair) => &pair.0,
            other => panic!("stacktrace must be a non-empty list; got {other:?}"),
        };
        match &head.0 {
            Repr::Tuple(elems) if elems.len() == 4 => {
                assert_eq!(
                    elems[2], args_list,
                    "top frame's 3rd element must be the error/2 Args list [1,2], not arity"
                );
                assert_ne!(
                    elems[2],
                    Term(Repr::Int(2)),
                    "top frame must NOT report the arity when error/2 supplies an arglist"
                );
            }
            other => panic!("expected a 4-tuple frame; got {other:?}"),
        }

        // The deeper (caller) frame still reports its arity, not the arglist.
        let tail = match &trace.0 {
            Repr::Cons(pair) => &pair.1,
            _ => unreachable!(),
        };
        let second = match &tail.0 {
            Repr::Cons(pair) => &pair.0,
            other => panic!("expected a second frame; got {other:?}"),
        };
        match &second.0 {
            Repr::Tuple(elems) if elems.len() == 4 => {
                assert_eq!(
                    elems[2],
                    Term(Repr::Int(2)),
                    "deeper frames keep arity; only the top frame gets the arglist"
                );
            }
            other => panic!("expected a 4-tuple frame; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // EEP-54: error_info map in the top stacktrace frame.
    //
    // OTP `build_stacktrace` (beam_common.c:1253,1285) feeds the error_info
    // map captured by `save_stacktrace` (beam_common.c:1030-1051) as the
    // `loc` argument for the top frame only, via `erts_build_mfa_item`.
    // The top frame's Extra (4th element) becomes `[{error_info, Map}]`
    // instead of `[]`.  Deeper frames always receive `[]`.
    //
    // References: EEP-54 (OTP 24+); bif.c:1452-1492 (error_3);
    // error.h:126 (EXC_ERROR_3); beam_common.c:1030-1051, 1253, 1285.
    // -----------------------------------------------------------------------

    /// EEP-54: `top_frame_error_info` appears as `[{error_info, Map}]` in the
    /// top frame's Extra proplist, and deeper frames still carry `[]`.
    #[test]
    fn build_stacktrace_term_attaches_error_info_to_top_frame() {
        use dreamvm_ir::FunctionIr;
        use dreamvm_term::SortedMap;

        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("eep54_mod").unwrap();
        let fn_name = atom_table.intern("g").unwrap();

        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 1,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            label_offsets,
        );

        // One caller frame so we have a deeper frame to verify it gets `[]`.
        let call_stack = vec![ReturnFrame {
            return_ip: 0,
            return_module: None,
            caller_y_top: 0, // stacktrace-only -- y_top restore not used here
        }];

        // The error_info map: an empty map #{} is a valid EEP-54 map term.
        let map = Term(Repr::Map(SortedMap::new(vec![])));

        let trace = build_stacktrace_term(&module, 0, &call_stack, None, None, false, Some(&map));

        // Top (head) frame: Extra must be `[{error_info, #{}}]`.
        let head = match &trace.0 {
            Repr::Cons(pair) => &pair.0,
            other => panic!("expected non-empty list; got {other:?}"),
        };
        match &head.0 {
            Repr::Tuple(elems) if elems.len() == 4 => {
                // 4th element must be [{error_info, Map}].
                match &elems[3].0 {
                    Repr::Cons(pair) => {
                        match &pair.0.0 {
                            Repr::Tuple(kv) if kv.len() == 2 => {
                                match &kv[0].0 {
                                    Repr::Atom(a) => assert_eq!(
                                        a.atom().as_str(),
                                        "error_info",
                                        "Extra key must be 'error_info'"
                                    ),
                                    other => panic!("expected atom key; got {other:?}"),
                                }
                                assert_eq!(kv[1], map, "Extra value must be the error_info map");
                            }
                            other => panic!("expected 2-tuple in Extra list; got {other:?}"),
                        }
                        assert_eq!(
                            pair.1,
                            Term(Repr::Nil),
                            "Extra list must have exactly one entry"
                        );
                    }
                    other => panic!("top frame Extra must be a Cons list; got {other:?}"),
                }
            }
            other => panic!("expected 4-tuple frame; got {other:?}"),
        }

        // Deeper (second) frame: Extra must be `[]`.
        let second = match &trace.0 {
            Repr::Cons(pair) => match &pair.1.0 {
                Repr::Cons(pair2) => &pair2.0,
                other => panic!("expected second frame; got {other:?}"),
            },
            _ => unreachable!(),
        };
        match &second.0 {
            Repr::Tuple(elems) if elems.len() == 4 => {
                assert_eq!(
                    elems[3],
                    Term(Repr::Nil),
                    "deeper frames must carry [] as Extra, not error_info"
                );
            }
            other => panic!("expected 4-tuple; got {other:?}"),
        }
    }

    /// Without error_info (None), the top frame's Extra is `[]`.
    #[test]
    fn build_stacktrace_term_no_error_info_top_frame_extra_is_nil() {
        use dreamvm_ir::FunctionIr;

        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("noei_mod").unwrap();
        let fn_name = atom_table.intern("h").unwrap();

        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            label_offsets,
        );

        let trace = build_stacktrace_term(&module, 0, &[], None, None, false, None);

        let head = match &trace.0 {
            Repr::Cons(pair) => &pair.0,
            other => panic!("expected non-empty list; got {other:?}"),
        };
        match &head.0 {
            Repr::Tuple(elems) if elems.len() == 4 => {
                assert_eq!(
                    elems[3],
                    Term(Repr::Nil),
                    "top frame Extra must be [] when no error_info is set"
                );
            }
            other => panic!("expected 4-tuple; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // A.9: erlang:process_info(self(), Key) -- execution-state keys served
    // from the running call stack by the interpreter intercept.
    //
    // The generic process-BIF cannot reach the call stack (it lives in
    // ProcessImpl, layer 7), so the self() case is intercepted in the CallExt
    // dispatch where `process.call_stack` and `cur_module`/`cur_ip` are live.
    // These tests build a module with an identifiable calling function and
    // assert the three keys derive their values from that frame.
    // -----------------------------------------------------------------------

    /// Build a module whose function `caller/0` (entry Label 1) calls
    /// `erlang:process_info(self(), Key)` then returns. X[0]/X[1] are
    /// pre-loaded by the caller, so the body is a single CallExt + Return:
    ///   ip 0: Label(1)
    ///   ip 1: CallExt(2, erlang:process_info/2)
    ///   ip 2: Return
    /// `function_at_ip(1)` resolves to `caller/0`, so the intercept reports it.
    fn process_info_caller_module(atom_table: &AtomTable) -> DreamModule {
        use dreamvm_ir::{ExtFunc, FunctionIr};
        let mod_name = atom_table.intern("pi_test").unwrap();
        let fn_name = atom_table.intern("caller").unwrap();
        let erlang_atom = atom_table.intern("erlang").unwrap();
        let pi_atom = atom_table.intern("process_info").unwrap();
        let dest = ExtFunc {
            module: erlang_atom,
            function: pi_atom,
            arity: 2,
        };
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt { arity: 2, dest },
            Instruction::Return,
        ];
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        )
    }

    /// `process_info(self(), current_function)` returns
    /// `{current_function, {pi_test, caller, 0}}` -- the MFA of the function
    /// that called process_info, matching OTP's "calling function" semantics.
    #[test]
    fn process_info_self_current_function_reports_caller_mfa() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = process_info_caller_module(&atom_table);
        let key = Term(Repr::Atom(atom_table.intern("current_function").unwrap()));

        let mut process = make_process();
        process.x_regs[0] = Term(Repr::Pid(process.pid.clone()));
        process.x_regs[1] = key;
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None).unwrap();
        match &result.0 {
            Repr::Tuple(kv) if kv.len() == 2 => {
                assert!(
                    matches!(&kv[0].0, Repr::Atom(a) if a.atom().as_str() == "current_function"),
                    "key tag must be current_function; got {:?}",
                    kv[0]
                );
                match &kv[1].0 {
                    Repr::Tuple(mfa) if mfa.len() == 3 => {
                        assert!(
                            matches!(&mfa[0].0, Repr::Atom(a) if a.atom().as_str() == "pi_test"),
                            "module must be pi_test; got {:?}",
                            mfa[0]
                        );
                        assert!(
                            matches!(&mfa[1].0, Repr::Atom(a) if a.atom().as_str() == "caller"),
                            "function must be caller; got {:?}",
                            mfa[1]
                        );
                        assert_eq!(mfa[2], Term(Repr::Int(0)), "arity must be 0");
                    }
                    other => panic!("expected {{M, F, A}} tuple, got {other:?}"),
                }
            }
            other => panic!("expected {{current_function, _}}, got {other:?}"),
        }
    }

    /// `process_info(self(), current_location)` returns the MFA item with a
    /// (v0.4-empty) location list: `{current_location, {pi_test, caller, 0, []}}`.
    #[test]
    fn process_info_self_current_location_reports_caller_mfa_with_loc() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = process_info_caller_module(&atom_table);
        let key = Term(Repr::Atom(atom_table.intern("current_location").unwrap()));

        let mut process = make_process();
        process.x_regs[0] = Term(Repr::Pid(process.pid.clone()));
        process.x_regs[1] = key;
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None).unwrap();
        match &result.0 {
            Repr::Tuple(kv) if kv.len() == 2 => {
                assert!(
                    matches!(&kv[0].0, Repr::Atom(a) if a.atom().as_str() == "current_location"),
                    "key tag must be current_location; got {:?}",
                    kv[0]
                );
                match &kv[1].0 {
                    Repr::Tuple(mfa) if mfa.len() == 4 => {
                        assert!(
                            matches!(&mfa[1].0, Repr::Atom(a) if a.atom().as_str() == "caller"),
                            "function must be caller; got {:?}",
                            mfa[1]
                        );
                        assert_eq!(mfa[3], Term(Repr::Nil), "v0.4 location must be []");
                    }
                    other => panic!("expected {{M, F, A, Loc}} tuple, got {other:?}"),
                }
            }
            other => panic!("expected {{current_location, _}}, got {other:?}"),
        }
    }

    /// `process_info(self(), current_stacktrace)` returns
    /// `{current_stacktrace, [{pi_test, caller, 0, []} | _]}` -- the live trace
    /// built from the running call stack, head frame = the calling function.
    #[test]
    fn process_info_self_current_stacktrace_builds_live_trace() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = process_info_caller_module(&atom_table);
        let key = Term(Repr::Atom(atom_table.intern("current_stacktrace").unwrap()));

        let mut process = make_process();
        process.x_regs[0] = Term(Repr::Pid(process.pid.clone()));
        process.x_regs[1] = key;
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None).unwrap();
        match &result.0 {
            Repr::Tuple(kv) if kv.len() == 2 => {
                assert!(
                    matches!(&kv[0].0, Repr::Atom(a) if a.atom().as_str() == "current_stacktrace"),
                    "key tag must be current_stacktrace; got {:?}",
                    kv[0]
                );
                // Head of the trace is the calling frame: {pi_test, caller, 0, []}.
                match &kv[1].0 {
                    Repr::Cons(pair) => match &pair.0.0 {
                        Repr::Tuple(frame) if frame.len() == 4 => {
                            assert!(
                                matches!(&frame[0].0, Repr::Atom(a) if a.atom().as_str() == "pi_test"),
                                "head frame module must be pi_test; got {:?}",
                                frame[0]
                            );
                            assert!(
                                matches!(&frame[1].0, Repr::Atom(a) if a.atom().as_str() == "caller"),
                                "head frame function must be caller; got {:?}",
                                frame[1]
                            );
                            assert_eq!(frame[2], Term(Repr::Int(0)), "head frame arity must be 0");
                            assert_eq!(frame[3], Term(Repr::Nil), "head frame loc must be []");
                        }
                        other => panic!("expected {{M,F,A,Loc}} head frame, got {other:?}"),
                    },
                    other => panic!("expected non-empty stacktrace list, got {other:?}"),
                }
            }
            other => panic!("expected {{current_stacktrace, _}}, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // process_info(self(), {dictionary, Key}) -- interp intercept
    //
    // Verifies that the interpreter-level self-intercept reads the live pdict
    // for the `{dictionary, Key}` tuple-key form (ERTS_PI_IX_DICTIONARY_LOOKUP).
    // This is the path :dbg uses to check its active trace session.
    // OTP source: erl_bif_info.c:2284 ERTS_PI_IX_DICTIONARY_LOOKUP;
    //             pi_arg2ix default arm (line 997).
    // -----------------------------------------------------------------------

    /// `process_info(self(), {dictionary, mykey})` returns
    /// `{{dictionary, mykey}, myval}` when `mykey` is in the live pdict.
    #[test]
    fn process_info_self_dict_tuple_key_returns_pdict_value() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = process_info_caller_module(&atom_table);

        let dict_atom = Term::atom(
            erly_symbols::Atom::from_utf8(b"dictionary").expect("dictionary is a valid atom"),
        );
        let mykey =
            Term::atom(erly_symbols::Atom::from_utf8(b"mykey").expect("mykey is a valid atom"));
        let myval = Term::from(42i64);

        let mut process = make_process();
        // Seed the pdict with mykey -> 42.
        process.pdict_put(mykey.clone(), myval.clone());
        // X[0] = self(), X[1] = {dictionary, mykey}.
        process.x_regs[0] = Term(Repr::Pid(process.pid.clone()));
        process.x_regs[1] = Term(Repr::Tuple(vec![dict_atom, mykey.clone()]));
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Expect `{{dictionary, mykey}, 42}`.
        let Repr::Tuple(outer) = &result.0 else {
            panic!("expected 2-tuple result, got {result:?}");
        };
        assert_eq!(outer.len(), 2, "result must be a 2-tuple");
        // Key: `{dictionary, mykey}`.
        let Repr::Tuple(key_inner) = &outer[0].0 else {
            panic!(
                "result key must be a tuple {{dictionary, Key}}, got {:?}",
                outer[0]
            );
        };
        assert_eq!(key_inner.len(), 2);
        assert!(
            matches!(&key_inner[0].0, Repr::Atom(a) if a.atom().as_str() == "dictionary"),
            "key[0] must be `dictionary`, got {:?}",
            key_inner[0]
        );
        assert!(
            matches!(&key_inner[1].0, Repr::Atom(a) if a.atom().as_str() == "mykey"),
            "key[1] must be `mykey`, got {:?}",
            key_inner[1]
        );
        // Value: 42.
        assert_eq!(outer[1], Term::from(42i64), "value must be 42");
    }

    /// `process_info(self(), {dictionary, absent_key})` returns
    /// `{{dictionary, absent_key}, undefined}` when the key is not in the pdict.
    #[test]
    fn process_info_self_dict_tuple_key_absent_returns_undefined() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let module = process_info_caller_module(&atom_table);

        let dict_atom = Term::atom(
            erly_symbols::Atom::from_utf8(b"dictionary").expect("dictionary is a valid atom"),
        );
        let absent_key = Term::atom(
            erly_symbols::Atom::from_utf8(b"absent_key").expect("absent_key is a valid atom"),
        );

        let mut process = make_process();
        // pdict is empty -- absent_key is not present.
        process.x_regs[0] = Term(Repr::Pid(process.pid.clone()));
        process.x_regs[1] = Term(Repr::Tuple(vec![dict_atom, absent_key.clone()]));
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Expect `{{dictionary, absent_key}, undefined}`.
        let Repr::Tuple(outer) = &result.0 else {
            panic!("expected 2-tuple result, got {result:?}");
        };
        assert_eq!(outer.len(), 2, "result must be a 2-tuple");
        assert!(
            matches!(&outer[1].0, Repr::Atom(a) if a.atom().as_str() == "undefined"),
            "absent key must return `undefined`, got {:?}",
            outer[1]
        );
    }

    // -----------------------------------------------------------------------
    // BifProcess::apply_fun stub: Process
    //
    // Verifies that the A1c real `apply_fun` implementation raises a typed
    // exception when called with a non-fun term.
    // -----------------------------------------------------------------------

    /// Calling `apply_fun` on a `Process` with a non-fun term raises
    /// `error:{badfun, Term}` (the real A1c implementation).
    ///
    /// The stub that raised `apply_fun_not_yet_implemented` was replaced at A1c;
    /// this test pins the new contract.
    #[test]
    fn apply_fun_with_non_fun_raises_badfun() {
        use dreamvm_bif_traits::BifProcess;
        use dreamvm_error::Class;

        let mut process = make_process();
        // Pass a non-fun term; the A1c impl raises error:{badfun, 42}.
        let fun_term = Term::from(42i64);
        let result = process.apply_fun(&fun_term, &[], None);

        let exc = result.expect_err("apply_fun must return Err for a non-fun term");
        assert_eq!(
            exc.class,
            Class::Error,
            "apply_fun non-fun exception class must be Error"
        );
        // Reason must be {badfun, 42}.
        match &exc.value.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "badfun"),
                    "exception reason tag must be 'badfun'; got {:?}",
                    elems[0]
                );
                assert_eq!(
                    elems[1],
                    Term::from(42i64),
                    "badfun payload must be the non-fun term 42"
                );
            }
            other => panic!("expected {{badfun, 42}}, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // A.18: apply_fun recursion depth-guard.
    //
    // apply_fun re-enters dispatch_loop on the native stack per nested fun
    // call. A pathological HO-BIF chain (a fun that itself drives a HO BIF,
    // unbounded) would overflow the OS stack and segfault -- strictly worse
    // than a typed error. The guard caps nesting at APPLY_FUN_MAX_DEPTH and
    // raises a catchable error:system_limit (OTP's resource-exhaustion
    // reason) instead. These tests pin: the cap fires gracefully (no crash),
    // the depth counter is restored after the unwind, and under-cap nesting
    // is unaffected.
    // -----------------------------------------------------------------------

    /// Under-cap nesting succeeds, and the depth counter returns to zero after
    /// the call -- proving the decrement fires on the normal-return path. A
    /// closure body that is the identity `Return` runs at depth 1 and leaves
    /// no residue.
    #[test]
    fn apply_fun_under_cap_succeeds_and_restores_depth() {
        use dreamvm_bif_traits::BifProcess;
        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("idmod").unwrap();
        let fn_name = atom_table.intern("-id/0-fun-0-").unwrap();
        // Closure body at Label(2): identity Return.
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        label_offsets.insert(Label(2), 2usize);
        let module = Arc::new(DreamModule::with_defaults(
            mod_name.clone(),
            Vec::new(),
            instructions,
            label_offsets,
        ));
        let bif_table = Arc::new(BifTable::new());

        let mut process = make_process();
        // apply_fun needs module + bif_table populated (normally set by
        // dispatch_loop entry); wire them directly for this unit test.
        process.module = Some(Arc::clone(&module));
        process.bif_table = Some(Arc::clone(&bif_table));

        let closure = Term::fun(FunClosure {
            module: mod_name,
            function: fn_name,
            arity: 1,
            fun_label: 2,
            env: vec![],
            index: 0,
            old_uniq: 0,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
            new_uniq: None,
        });

        assert_eq!(
            process.apply_fun_depth, 0,
            "fresh process starts at depth 0"
        );
        let result = process
            .apply_fun(&closure, &[Term::from(7i64)], None)
            .expect("under-cap apply_fun of an identity closure must succeed");
        assert_eq!(result, Term::from(7i64), "identity closure returns its arg");
        assert_eq!(
            process.apply_fun_depth, 0,
            "depth must be restored to 0 after a normal return"
        );
    }

    /// When the depth is already at the cap, the next `apply_fun` raises
    /// `error:system_limit` WITHOUT recursing, and the counter is left exactly
    /// at the cap (not stuck at cap+1) so a caught system_limit does not poison
    /// later calls. This pins the exception-unwind decrement path directly.
    #[test]
    fn apply_fun_at_cap_raises_and_does_not_leak_depth() {
        use dreamvm_bif_traits::BifProcess;
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let mod_name = atom_table.intern("idmod2").unwrap();
        let fn_name = atom_table.intern("-id/0-fun-0-").unwrap();
        let instructions = vec![Instruction::Label { n: 2 }, Instruction::Return];
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(2), 0usize);
        let module = Arc::new(DreamModule::with_defaults(
            mod_name.clone(),
            Vec::new(),
            instructions,
            label_offsets,
        ));
        let bif_table = Arc::new(BifTable::new());

        let mut process = make_process();
        process.module = Some(Arc::clone(&module));
        process.bif_table = Some(Arc::clone(&bif_table));
        // Park the counter at the cap: the next entry must refuse.
        process.apply_fun_depth = APPLY_FUN_MAX_DEPTH;

        let closure = Term::fun(FunClosure {
            module: mod_name,
            function: fn_name,
            arity: 1,
            fun_label: 2,
            env: vec![],
            index: 0,
            old_uniq: 0,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
            new_uniq: None,
        });

        let exc = process
            .apply_fun(&closure, &[Term::from(1i64)], None)
            .expect_err("apply_fun at the cap must refuse with an exception");
        assert_eq!(exc.class, Class::Error);
        assert!(
            matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "system_limit"),
            "expected error:system_limit, got {:?}",
            exc.value
        );
        assert_eq!(
            process.apply_fun_depth, APPLY_FUN_MAX_DEPTH,
            "the refused entry must not leave the counter incremented past the cap"
        );
    }

    // -----------------------------------------------------------------------
    // v0.4 A1c follow-up: `apply` opcode raises catchable error:undef rather
    // than the non-catchable InterpError::FunctionNotFound, and rejects
    // cross-module dispatch with the same error per BEAM Principle 4.
    // -----------------------------------------------------------------------

    /// `apply/3` with a module operand that does not match the loaded module
    /// raises a catchable `error:undef`.
    ///
    /// Pre-fix: silently routed to the current module if a matching F/arity
    /// existed locally, otherwise returned the non-catchable
    /// `InterpError::FunctionNotFound`.  Both are BEAM-compat divergences.
    #[test]
    fn apply_with_foreign_module_raises_catchable_undef() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let other_mod = atom_table.intern("other_mod").unwrap();
        let f = atom_table.intern("f").unwrap();
        let bif_table = BifTable::new();
        let module = minimal_module(vec![Instruction::Apply { arity: 0 }]);
        let mut process = make_process();
        // X[0] = Module (different from the loaded module's name "test");
        // X[1] = Function.
        process.x_regs[0] = Term(Repr::Atom(other_mod));
        process.x_regs[1] = Term(Repr::Atom(f));
        process.ip = 0;

        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error, "expected error class");
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "undef"),
                    "expected error:undef, got {:?}",
                    exc.value
                );
            }
            other => panic!("expected catchable Exception(error:undef), got {other:?}"),
        }
    }

    /// `apply/3` to an unknown F/arity in the loaded module raises a catchable
    /// `error:undef` (not the non-catchable `InterpError::FunctionNotFound`).
    #[test]
    fn apply_to_unknown_function_raises_catchable_undef() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let this_mod = atom_table.intern("test").unwrap();
        let missing = atom_table.intern("does_not_exist").unwrap();
        let bif_table = BifTable::new();
        let module = minimal_module(vec![Instruction::Apply { arity: 0 }]);
        let mut process = make_process();
        process.x_regs[0] = Term(Repr::Atom(this_mod));
        process.x_regs[1] = Term(Repr::Atom(missing));
        process.ip = 0;

        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "undef"),
                    "expected error:undef, got {:?}",
                    exc.value
                );
            }
            other => panic!("expected catchable Exception(error:undef), got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // v0.4 A1a: constructed-IR unit tests for the 14 structural opcodes
    // -----------------------------------------------------------------------

    // Jump: unconditional branch skips fall-through
    #[test]
    fn jump_branches_unconditionally() {
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::Jump { label: Label(2) }, // ip 0: jump past ip 1
            Instruction::Move {
                // ip 1: never reached
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Label { n: 2 }, // ip 2
            Instruction::Move {
                // ip 3
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Return, // ip 4
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(42i64));
    }

    // CaseEnd: raises error:{case_clause, V}
    #[test]
    fn case_end_raises_case_clause() {
        use dreamvm_error::Class;
        let bif_table = BifTable::new();
        let module = minimal_module(vec![Instruction::CaseEnd {
            src: Operand::Literal(Term::from(99i64)),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                // value must be {case_clause, 99}
                match &exc.value.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        assert!(
                            matches!(&elems[0].0, Repr::Atom(_)),
                            "first elem must be atom case_clause"
                        );
                        assert_eq!(elems[1], Term::from(99i64));
                    }
                    other => panic!("expected {{case_clause, 99}} tuple, got {other:?}"),
                }
            }
            other => panic!("expected Exception, got {other:?}"),
        }
    }

    // CaseEnd inside a catch frame must be caught, not escape to the scheduler.
    // OTP routes case_clause through handle_error / the catch stack like any
    // other in-loop exception (beam_emu.c handle_error). A case_clause raised
    // inside try/catch is therefore catchable.
    #[test]
    fn case_end_routes_through_catch_frame() {
        let bif_table = BifTable::new();
        // Layout:
        //   ip 0: Allocate(1, 0)            -- one Y slot for catch
        //   ip 1: Catch { y: 0, fail: L1 }  -- push catch frame; handler at L1
        //   ip 2: CaseEnd { src: 99 }        -- raises {case_clause, 99}; -> L1
        //   ip 3: Return                     -- unreachable
        //   ip 4: Label(1)                   -- handler entry
        //   ip 5: Move X[1] -> X[0]          -- surface caught reason
        //   ip 6: Return
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Catch {
                y: 0,
                fail: Label(1),
            },
            Instruction::CaseEnd {
                src: Operand::Literal(Term::from(99i64)),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        // Must NOT escape as Err -- the catch frame handles it.
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0].0, Repr::Atom(_)),
                    "first elem must be atom case_clause"
                );
                assert_eq!(elems[1], Term::from(99i64));
            }
            other => panic!("expected {{case_clause, 99}} caught tuple, got {other:?}"),
        }
    }

    // GetHd: extracts head from a cons cell
    #[test]
    fn get_hd_extracts_cons_head() {
        let bif_table = BifTable::new();
        let head = Term::from(7i64);
        let tail = Term::from(8i64);
        let cons = Term(Repr::Cons(Box::new((head.clone(), tail))));
        let module = minimal_module(vec![
            Instruction::GetHd {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = cons;
        process.x_regs[0] = process.x_regs[0].clone(); // keep X[0] as return
        process.ip = 0;
        // Run -- X[0] is the return value (cons); we verify X[1]
        let _ = run(&mut process, &module, &bif_table, None);
        assert_eq!(process.x_regs[1], head);
    }

    // GetTl: extracts tail from a cons cell
    #[test]
    fn get_tl_extracts_cons_tail() {
        let bif_table = BifTable::new();
        let head = Term::from(1i64);
        let tail = Term::from(2i64);
        let cons = Term(Repr::Cons(Box::new((head, tail.clone()))));
        let module = minimal_module(vec![
            Instruction::GetTl {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = cons;
        process.ip = 0;
        let _ = run(&mut process, &module, &bif_table, None);
        assert_eq!(process.x_regs[1], tail);
    }

    // GetList: splits cons into head and tail
    #[test]
    fn get_list_splits_cons() {
        let bif_table = BifTable::new();
        let head = Term::from(10i64);
        let tail = Term::from(20i64);
        let cons = Term(Repr::Cons(Box::new((head.clone(), tail.clone()))));
        let module = minimal_module(vec![
            Instruction::GetList {
                src: Operand::Register(Register::X(0)),
                hd: Register::X(1),
                tl: Register::X(2),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = cons;
        process.ip = 0;
        let _ = run(&mut process, &module, &bif_table, None);
        assert_eq!(process.x_regs[1], head);
        assert_eq!(process.x_regs[2], tail);
    }

    // IsMap: branches to fail on non-map
    #[test]
    fn is_map_falls_through_on_map_branches_on_non_map() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();

        // Test with a map: should fall through to Move(42) -> Return
        let map_val = Term::map_from_pairs(vec![]);
        let module_map = minimal_module(vec![
            Instruction::IsMap {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = map_val;
        process.ip = 0;
        let result = run(&mut process, &module_map, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(42i64), "map: should fall through");

        // Test with a non-map: should branch to fail
        let non_map = {
            let idx = atom_table.intern("not_a_map").unwrap();
            Term(Repr::Atom(idx))
        };
        let mut process2 = make_process();
        process2.x_regs[0] = non_map;
        process2.ip = 0;
        let result2 = run(&mut process2, &module_map, &bif_table, None).unwrap();
        assert_eq!(result2, Term::from(-1i64), "non-map: should branch to fail");
    }

    // IsTuple: branches to fail on non-tuple
    #[test]
    fn is_tuple_falls_through_on_tuple_branches_on_non_tuple() {
        let bif_table = BifTable::new();
        let tuple_val = Term(Repr::Tuple(vec![Term::from(1i64)]));
        let module = minimal_module(vec![
            Instruction::IsTuple {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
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
        process.x_regs[0] = tuple_val;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(1i64), "tuple: should fall through");

        let mut process2 = make_process();
        process2.x_regs[0] = Term::from(42i64); // not a tuple
        process2.ip = 0;
        let result2 = run(&mut process2, &module, &bif_table, None).unwrap();
        assert_eq!(
            result2,
            Term::from(0i64),
            "non-tuple: should branch to fail"
        );
    }

    // is_reference/1 returns true for NIF resources. In OTP a resource is a
    // magic reference (carries _TAG_HEADER_REF), so is_ref() -- and the
    // is_reference guard -- accept it. OTP ref: erl_term.h:1001-1002,1024.
    #[test]
    fn is_reference_accepts_resource() {
        use dreamvm_term::resource::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;

        struct DummyResource;
        impl ErasedResource for DummyResource {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::IsReference {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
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

        let resource = Term::resource(ResourceRef::from_erased(
            Arc::new(DummyResource),
            "test_resource",
        ));
        let mut process = make_process();
        process.x_regs[0] = resource;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        assert_eq!(
            result,
            Term::from(1i64),
            "resource: is_reference should fall through (true)"
        );

        // Sanity: a non-reference still branches to fail.
        let mut process2 = make_process();
        process2.x_regs[0] = Term::from(42i64);
        process2.ip = 0;
        let result2 = run(&mut process2, &module, &bif_table, None).unwrap();
        assert_eq!(result2, Term::from(0i64), "integer: is_reference is false");
    }

    // SelectTupleArity: dispatches on tuple arity
    #[test]
    fn select_tuple_arity_dispatches_on_arity() {
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            // ip 0: select_tuple_arity: {1-elem} -> L1, {2-elem} -> L2, else -> fail L3
            Instruction::SelectTupleArity {
                src: Operand::Register(Register::X(0)),
                fail: Label(3),
                cases: vec![(1, Label(1)), (2, Label(2))],
            },
            // ip 1: Label(1) -- arity 1 branch
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(100i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 4: Label(2) -- arity 2 branch
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(Term::from(200i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 7: Label(3) -- fail/other branch
            Instruction::Label { n: 3 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);

        // arity 1 -> 100
        let mut p = make_process();
        p.x_regs[0] = Term(Repr::Tuple(vec![Term::from(0i64)]));
        p.ip = 0;
        assert_eq!(
            run(&mut p, &module, &bif_table, None).unwrap(),
            Term::from(100i64)
        );

        // arity 2 -> 200
        let mut p2 = make_process();
        p2.x_regs[0] = Term(Repr::Tuple(vec![Term::from(0i64), Term::from(1i64)]));
        p2.ip = 0;
        assert_eq!(
            run(&mut p2, &module, &bif_table, None).unwrap(),
            Term::from(200i64)
        );

        // arity 3 -> fail (-1)
        let mut p3 = make_process();
        p3.x_regs[0] = Term(Repr::Tuple(vec![
            Term::from(0i64),
            Term::from(1i64),
            Term::from(2i64),
        ]));
        p3.ip = 0;
        assert_eq!(
            run(&mut p3, &module, &bif_table, None).unwrap(),
            Term::from(-1i64)
        );
    }

    // Trim: shrinks Y-register frame by words slots
    #[test]
    fn trim_shrinks_y_frame() {
        let bif_table = BifTable::new();
        // Allocate 3 Y-slots, write values, trim 2, verify remaining 1 slot.
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 3,
                live: 0,
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(10i64)),
                dst: Register::Y(0),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(20i64)),
                dst: Register::Y(1),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(30i64)),
                dst: Register::Y(2),
            },
            Instruction::Trim {
                words: 2,
                remaining: 1,
            },
            // After trim 2 from 3 slots: y_stack has 1 slot remaining.
            // The remaining slot should be the one that was Y(2) before trim.
            // In DREAM's layout: after draining the bottom 2 elements,
            // the top (only remaining) slot corresponds to the value written
            // to Y(2) in the pre-trim frame.
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Frame layout after Allocate(3) and writes (DREAM Vec, bottom-to-top):
        //   index 0 = Y(2) = 30,  index 1 = Y(1) = 20,  index 2 = Y(0) = 10
        //   y_stack = [30, 20, 10]  (Y(idx) = y_stack[len-1-idx])
        //
        // BEAM `trim 2 1`: E advances by 2, making old Y(2) the new Y(0).
        // In DREAM's Vec: truncate(len - 2) removes the last 2 elements
        // (old Y(0)=10 and Y(1)=20), leaving y_stack = [30].
        // New Y(0) = y_stack[0] = 30.
        assert_eq!(
            result,
            Term::from(30i64),
            "trim: Y(0) after trim should be old Y(2) = 30"
        );
    }

    // GetMapElements: extracts values by key
    #[test]
    fn get_map_elements_extracts_values() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let key_idx = atom_table.intern("k").unwrap();
        let key_term = Term(Repr::Atom(key_idx));
        let val = Term::from(55i64);
        let map = Term::map_from_pairs(vec![(key_term.clone(), val.clone())]);

        let module = minimal_module(vec![
            Instruction::GetMapElements {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
                pairs: vec![(Operand::Literal(key_term), Register::X(1))],
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = map;
        process.ip = 0;
        let _ = run(&mut process, &module, &bif_table, None);
        assert_eq!(process.x_regs[1], val);
    }

    // PutMapAssoc: inserts/updates key in map
    #[test]
    fn put_map_assoc_inserts_key() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let k1 = atom_table.intern("a").unwrap();
        let key = Term(Repr::Atom(k1));
        let new_val = Term::from(99i64);
        let map = Term::map_from_pairs(vec![]); // empty map

        let module = minimal_module(vec![
            Instruction::PutMapAssoc {
                fail: Label::NO_FAIL,
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
                pairs: vec![(
                    Operand::Literal(key.clone()),
                    Operand::Literal(new_val.clone()),
                )],
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = map;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Result should be #{a => 99}
        match &result.0 {
            Repr::Map(pairs) => {
                assert_eq!(pairs.len(), 1);
                assert_eq!(pairs[0].0, key);
                assert_eq!(pairs[0].1, new_val);
            }
            other => panic!("expected Map, got {other:?}"),
        }
    }

    // UpdateRecord: produces a new tuple with selected fields updated
    #[test]
    fn update_record_copies_tuple_with_updated_fields() {
        let bif_table = BifTable::new();
        // Source tuple: {a, b, c} as integers {1, 2, 3}
        let src_tuple = Term(Repr::Tuple(vec![
            Term::from(1i64),
            Term::from(2i64),
            Term::from(3i64),
        ]));
        // update_record: size=3, offset=2 (1-based), new_val=99
        let module = minimal_module(vec![
            Instruction::UpdateRecord {
                size: 3,
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
                updates: vec![(2, Operand::Literal(Term::from(99i64)))],
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = src_tuple;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // Result should be {1, 99, 3}
        match &result.0 {
            Repr::Tuple(elems) => {
                assert_eq!(elems.len(), 3);
                assert_eq!(elems[0], Term::from(1i64));
                assert_eq!(elems[1], Term::from(99i64));
                assert_eq!(elems[2], Term::from(3i64));
            }
            other => panic!("expected Tuple, got {other:?}"),
        }
    }

    // Fixture-level tests: load real .beam files and run them
    #[test]
    fn fixture_jump_test_branch_yes_for_positive() {
        let result = run_fixture("jump_test", "branch", &[Term::from(1i64)]).unwrap();
        let atom_table = make_atom_table();
        let yes_idx = atom_table.intern("yes").unwrap();
        assert!(matches!(&result.0, Repr::Atom(a) if *a == yes_idx));
    }

    #[test]
    fn fixture_jump_test_branch_no_for_zero() {
        let result = run_fixture("jump_test", "branch", &[Term::from(0i64)]).unwrap();
        let atom_table = make_atom_table();
        let no_idx = atom_table.intern("no").unwrap();
        assert!(matches!(&result.0, Repr::Atom(a) if *a == no_idx));
    }

    #[test]
    fn fixture_function_clause_test_hit_a() {
        let atom_table = make_atom_table();
        let a_idx = atom_table.intern("a").unwrap();
        let arg = Term(Repr::Atom(a_idx));
        let result = run_fixture("function_clause_test", "test", &[arg]).unwrap();
        let hit_a_idx = atom_table.intern("hit_a").unwrap();
        assert!(matches!(&result.0, Repr::Atom(a) if *a == hit_a_idx));
    }

    // OTP compiles `test(a) -> hit_a; test(b) -> hit_b.` to `select_val` with
    // default label pointing to `func_info`. Reaching `func_info` with a
    // non-matching argument raises `function_clause` (not `case_clause`);
    // `case_clause` is reserved for a `case X of ... end` expression with no
    // matching arm. C BEAM confirms: `test(c)` raises
    // `{function_clause, [{function_clause_test, test, [c], [...]}]}`.
    //
    // OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`.
    #[test]
    fn fixture_function_clause_test_raises_function_clause_for_unknown() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let c_idx = atom_table.intern("c").unwrap();
        let arg = Term(Repr::Atom(c_idx));
        let result = run_fixture("function_clause_test", "test", &[arg]);
        match result {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(exc.class, Class::Error);
                // The exception value is the atom `function_clause`.
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "function_clause"),
                    "expected function_clause atom, got {:?}",
                    exc.value
                );
            }
            other => panic!("expected function_clause exception, got {other:?}"),
        }
    }

    #[test]
    fn fixture_cons_ops_head() {
        let cons = Term(Repr::Cons(Box::new((Term::from(42i64), Term(Repr::Nil)))));
        let result = run_fixture("cons_ops_test", "head", &[cons]).unwrap();
        assert_eq!(result, Term::from(42i64));
    }

    #[test]
    fn fixture_cons_ops_tail() {
        let cons = Term(Repr::Cons(Box::new((Term::from(1i64), Term::from(2i64)))));
        let result = run_fixture("cons_ops_test", "tail", &[cons]).unwrap();
        assert_eq!(result, Term::from(2i64));
    }

    #[test]
    fn fixture_select_arity_one() {
        let t1 = Term(Repr::Tuple(vec![Term::from(0i64)]));
        let result = run_fixture("select_arity_test", "arity", &[t1]).unwrap();
        let atom_table = make_atom_table();
        let one_idx = atom_table.intern("one").unwrap();
        assert!(matches!(&result.0, Repr::Atom(a) if *a == one_idx));
    }

    #[test]
    fn fixture_select_arity_two() {
        let t2 = Term(Repr::Tuple(vec![Term::from(0i64), Term::from(1i64)]));
        let result = run_fixture("select_arity_test", "arity", &[t2]).unwrap();
        let atom_table = make_atom_table();
        let two_idx = atom_table.intern("two").unwrap();
        assert!(matches!(&result.0, Repr::Atom(a) if *a == two_idx));
    }

    #[test]
    fn fixture_trim_test_compute() {
        // trim_test:f(3, 4) = double(double(3+4)) = double(14) = 28
        // f(A, B) = double(double(A)) + ... wait: f(A, B) = D = double(A); double(D + B)
        // double(x) = x * 2
        // f(3, 4): D = double(3) = 6; double(6 + 4) = double(10) = 20
        let result = run_fixture("trim_test", "f", &[Term::from(3i64), Term::from(4i64)]).unwrap();
        assert_eq!(result, Term::from(20i64));
    }

    #[test]
    fn fixture_update_record_shift_x() {
        // shift_x(#point{x=1, y=2, z=3}, 10) should return #point{x=11, y=2, z=3}
        // Record tuple: {point, 1, 2, 3}
        let atom_table = make_atom_table();
        let point_idx = atom_table.intern("point").unwrap();
        let src = Term(Repr::Tuple(vec![
            Term(Repr::Atom(point_idx)),
            Term::from(1i64),
            Term::from(2i64),
            Term::from(3i64),
        ]));
        let result = run_fixture("update_record_test", "shift_x", &[src, Term::from(10i64)]);
        match result {
            Ok(t) => match &t.0 {
                Repr::Tuple(elems) if elems.len() == 4 => {
                    assert_eq!(elems[1], Term::from(11i64), "x should be 11");
                    assert_eq!(elems[2], Term::from(2i64), "y should stay 2");
                }
                other => panic!("expected 4-tuple, got {other:?}"),
            },
            Err(e) => panic!("shift_x raised: {e:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // v0.4 A1b: constructed-IR unit tests for 7 try/catch + guard opcodes
    // -----------------------------------------------------------------------

    // IsNonemptyList: falls through on Cons; branches to fail on non-Cons
    #[test]
    fn is_nonempty_list_falls_through_on_cons_branches_on_non_cons() {
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::IsNonemptyList {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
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

        // Cons cell: should fall through.
        let cons = Term(Repr::Cons(Box::new((Term::from(42i64), Term(Repr::Nil)))));
        let mut p = make_process();
        p.x_regs[0] = cons;
        p.ip = 0;
        let result = run(&mut p, &module, &bif_table, None).unwrap();
        assert_eq!(result, Term::from(1i64), "cons: should fall through");

        // Nil: should branch to fail (nil is not a non-empty list).
        let mut p2 = make_process();
        p2.x_regs[0] = Term(Repr::Nil);
        p2.ip = 0;
        let result2 = run(&mut p2, &module, &bif_table, None).unwrap();
        assert_eq!(result2, Term::from(0i64), "nil: should branch to fail");

        // Integer: should branch to fail.
        let mut p3 = make_process();
        p3.x_regs[0] = Term::from(99i64);
        p3.ip = 0;
        let result3 = run(&mut p3, &module, &bif_table, None).unwrap();
        assert_eq!(result3, Term::from(0i64), "integer: should branch to fail");
    }

    // BadRecord: raises error:{badrecord, Src} via catch frame; the exception
    // is routed to the catch handler if one is installed.
    #[test]
    fn bad_record_raises_exception_caught_by_catch_frame() {
        let bif_table = BifTable::new();
        // Module layout:
        //   ip 0: Allocate(1, 0)            -- one Y slot for catch
        //   ip 1: Catch { y: 0, fail: L1 } -- push catch frame; handler at L1
        //   ip 2: BadRecord { src: X(0) }   -- raises; routed to L1
        //   ip 3: (unreachable)
        //   ip 4: Label(1)                  -- catch handler entry
        //   ip 5: Return                    -- return X[0] (which holds exc or transform)
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Catch {
                y: 0,
                fail: Label(1),
            },
            Instruction::BadRecord {
                src: Operand::Register(Register::X(0)),
            },
            // unreachable: move 0 then return would be "no-exception path"
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            // Handler: X[0] == NON_VALUE on entry; catch_end would transform it.
            // Here we just verify X[1] holds the badrecord reason.
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let bad_val = Term::from(42i64);
        let mut process = make_process();
        process.x_regs[0] = bad_val.clone();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // X[1] on handler entry = exception value = {badrecord, 42}
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                assert_eq!(
                    elems[1], bad_val,
                    "badrecord tuple must contain the offending value"
                );
            }
            other => panic!("expected badrecord tuple, got {other:?}"),
        }
        // X[3] holds class atom; verify exception class was Error.
        let class_term = &process.x_regs[3];
        match &class_term.0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "error", "class must be error"),
            other => panic!("expected class atom, got {other:?}"),
        }
    }

    // Catch + CatchEnd: normal path (no exception) just pops frame; X[0] unchanged.
    #[test]
    fn catch_end_noop_on_normal_path() {
        let bif_table = BifTable::new();
        // Layout:
        //   Allocate(1, 0)
        //   Catch { y: 0, fail: L1 }
        //   Move(99 -> X[0])
        //   CatchEnd { y: 0 }
        //   Return
        //   Label(1) / Return  (handler; unreachable on normal path)
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Catch {
                y: 0,
                fail: Label(1),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(99i64)),
                dst: Register::X(0),
            },
            Instruction::CatchEnd { y: 0 },
            Instruction::Return,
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
        assert_eq!(
            result,
            Term::from(99i64),
            "normal path: X[0] must be 99 after catch_end"
        );
    }

    // CatchEnd exception path: throw class -> X[0] = thrown value (X[1]).
    #[test]
    fn catch_end_throw_class_exposes_thrown_value() {
        let bif_table = BifTable::new();
        // Simulate the post-exception state that raise_exception sets up:
        // X[0] = NON_VALUE, X[1] = reason, X[2] = [], X[3] = 'throw'.
        // Then CatchEnd should set X[0] = X[1].
        //
        // Rather than triggering a real exception (which requires a BIF), we
        // construct the module so that BadRecord routes through catch_end.
        // Layout:
        //   Allocate(1, 0)
        //   Catch { y: 0, fail: L_handler }
        //   BadRecord { src: X(0) }          -- raises error:{badrecord, X(0)}
        //   (unreachable normal path)
        //   Return
        //   Label(L_handler)
        //   -- on entry: X[0]=NON_VALUE, X[1]={badrecord,V}, X[2]=[], X[3]=error
        //   CatchEnd { y: 0 }
        //   -- after catch_end on error class: X[0] = {'EXIT', {badrecord,V}}
        //   Return
        //
        // We need a throw-class exception. The only way to produce one from the
        // constructed IR without a BIF is to manually wire the X registers in a
        // two-module test: set up a module that just does CatchEnd with the
        // registers already populated.
        //
        // Use the direct approach: build a module whose first instructions are
        // a Catch, then a move of NON_VALUE + class setup via the register
        // pre-population trick (pre-populate before run so the handler fires),
        // but note that run() sets ip=0 fresh. Instead test via the error-class
        // path (BadRecord always raises error) and check the {'EXIT', Reason}
        // wrapping.
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Catch {
                y: 0,
                fail: Label(1),
            },
            Instruction::BadRecord {
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            // Handler: CatchEnd converts error class to
            // {'EXIT', {Reason, Stacktrace}}.
            Instruction::CatchEnd { y: 0 },
            Instruction::Return,
        ]);
        let bad_val = Term::from(7i64);
        let mut process = make_process();
        process.x_regs[0] = bad_val.clone();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // CatchEnd on error class:
        //   X[0] = {'EXIT', {{badrecord, 7}, Stacktrace}}
        // OTP wraps the error class reason with its stacktrace via
        // add_stacktrace before the {'EXIT', _} wrap. Per
        // erts/emulator/beam/jit/x86/instr_common.cpp emit_catch_end_shared.
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) => assert_eq!(a.atom().as_str(), "EXIT"),
                    other => panic!("expected 'EXIT' atom, got {other:?}"),
                }
                // elems[1] = {Reason, Stacktrace} = {{badrecord, 7}, Stack}
                match &elems[1].0 {
                    Repr::Tuple(inner) if inner.len() == 2 => {
                        // inner[0] = {badrecord, 7}
                        match &inner[0].0 {
                            Repr::Tuple(reason) if reason.len() == 2 => {
                                assert_eq!(reason[1], bad_val, "badrecord payload must be 7");
                            }
                            other => panic!("expected {{badrecord, 7}}, got {other:?}"),
                        }
                        // inner[1] = stacktrace -- a (possibly empty) list.
                        match &inner[1].0 {
                            Repr::Nil | Repr::Cons(_) => {}
                            other => panic!("expected stacktrace list, got {other:?}"),
                        }
                    }
                    other => panic!("expected {{Reason, Stacktrace}}, got {other:?}"),
                }
            }
            other => panic!("expected {{'EXIT', ...}} tuple, got {other:?}"),
        }
    }

    // Try + TryEnd: normal path (no exception) pops frame; X[0] unchanged.
    #[test]
    fn try_end_noop_on_normal_path() {
        let bif_table = BifTable::new();
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Try {
                y: 0,
                fail: Label(1),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(55i64)),
                dst: Register::X(0),
            },
            Instruction::TryEnd { y: 0 },
            Instruction::Return,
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
        assert_eq!(
            result,
            Term::from(55i64),
            "try normal path: X[0] must be 55 after try_end"
        );
    }

    // Try + TryCase: on exception path, TryCase sets X[0] = X[3] (class atom).
    #[test]
    fn try_case_sets_class_from_x3_on_exception_path() {
        let bif_table = BifTable::new();
        // Layout:
        //   Allocate(1, 0)
        //   Try { y: 0, fail: L1 }
        //   BadRecord { src: X(0) }    -- raises error
        //   (unreachable)
        //   Return
        //   Label(1)
        //   TryCase { y: 0 }           -- X[0] = X[3] (class = 'error')
        //   Return                      -- return class atom
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Try {
                y: 0,
                fail: Label(1),
            },
            Instruction::BadRecord {
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::TryCase { y: 0 },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(0i64);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None).unwrap();
        // After try_case: X[0] = X[3] = class atom 'error'.
        match &result.0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "error",
                "try_case must expose class atom 'error' in X[0]"
            ),
            other => panic!("expected class atom 'error', got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // try_catch_test.beam fixture tests -- exercises all 5 try/catch opcodes
    // from real compiled Erlang code.
    // -----------------------------------------------------------------------

    // catch_throw/1: `catch throw(V)` returns V directly (throw class).
    // Exercises: catch / catch_end on the throw path (X[0] = X[1]).
    #[test]
    fn fixture_catch_throw_returns_thrown_value() {
        let val = Term::from(42i64);
        let result =
            run_fixture("try_catch_test", "catch_throw", std::slice::from_ref(&val)).unwrap();
        assert_eq!(result, val, "catch_throw must return the thrown value");
    }

    // try_error/1: `try erlang:error(R) catch error:R -> {caught,R} end`
    // returns {caught, Reason}.
    // Exercises: try / try_case on the error path; X[0]=X[3] (class atom).
    #[test]
    fn fixture_try_error_returns_caught_tuple() {
        let atom_table = make_atom_table();
        let reason_idx = atom_table.intern("boom").unwrap();
        let reason = Term(Repr::Atom(reason_idx.clone()));
        let result =
            run_fixture("try_catch_test", "try_error", std::slice::from_ref(&reason)).unwrap();
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) => {
                        assert_eq!(
                            a.atom().as_str(),
                            "caught",
                            "first element must be 'caught'"
                        )
                    }
                    other => panic!("expected 'caught' atom, got {other:?}"),
                }
                assert_eq!(elems[1], reason, "second element must be the reason");
            }
            other => panic!("expected {{caught, boom}}, got {other:?}"),
        }
    }

    // safe_divide/2 normal path: returns {ok, Q}.
    // Exercises: try / try_end on the non-exception path.
    #[test]
    fn fixture_safe_divide_normal_returns_ok_tuple() {
        let result = run_fixture(
            "try_catch_test",
            "safe_divide",
            &[Term::from(10i64), Term::from(2i64)],
        )
        .unwrap();
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) => {
                        assert_eq!(a.atom().as_str(), "ok", "first element must be 'ok'")
                    }
                    other => panic!("expected 'ok' atom, got {other:?}"),
                }
                assert_eq!(elems[1], Term::from(5i64), "10 div 2 must be 5");
            }
            other => panic!("expected {{ok, 5}}, got {other:?}"),
        }
    }

    // safe_divide/2 divide-by-zero path: returns {error, badarith}.
    // Exercises: try / try_case when gc_bif raises error:badarith.
    #[test]
    fn fixture_safe_divide_by_zero_returns_error_badarith() {
        let atom_table = make_atom_table();
        let badarith_idx = atom_table.intern("badarith").unwrap();
        let result = run_fixture(
            "try_catch_test",
            "safe_divide",
            &[Term::from(10i64), Term::from(0i64)],
        )
        .unwrap();
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 2 => {
                match &elems[0].0 {
                    Repr::Atom(a) => {
                        assert_eq!(a.atom().as_str(), "error", "first element must be 'error'")
                    }
                    other => panic!("expected 'error' atom, got {other:?}"),
                }
                match &elems[1].0 {
                    Repr::Atom(a) => {
                        assert_eq!(*a, badarith_idx, "second element must be 'badarith' atom")
                    }
                    other => panic!("expected 'badarith' atom, got {other:?}"),
                }
            }
            other => panic!("expected {{error, badarith}}, got {other:?}"),
        }
    }

    // crash_capture_stack/0: `try error(boom) catch C:R:S -> {C,R,S} end`
    // returns {error, boom, [{Mod, Fun, Arity, Loc} | _]}. Exercises the
    // `build_stacktrace` opcode (OTP #153): the runtime materialises a raw
    // stacktrace handle in X[2], the compiler emits `move x(2) -> x(0)` then
    // `build_stacktrace`, and the opcode body materialises the list.
    //
    // The boot_executor integration test catches the v0.4 `x_regs[0] = Nil`
    // placeholder at end-to-end level; this is the dedicated unit test that
    // pins the opcode's contract to the simplest possible fixture so a
    // regression fails one assertion instead of a multi-process boot.
    #[test]
    fn fixture_crash_capture_stack_returns_populated_trace() {
        let result = run_fixture("try_catch_test", "crash_capture_stack", &[]).unwrap();
        let elems = match &result.0 {
            Repr::Tuple(e) if e.len() == 3 => e,
            other => panic!("expected 3-tuple {{C, R, S}}, got {other:?}"),
        };
        // Class is the atom 'error'.
        match &elems[0].0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "error", "class must be 'error'"),
            other => panic!("expected class atom 'error', got {other:?}"),
        }
        // Reason is the atom 'boom' (matches erlang:error(boom)).
        match &elems[1].0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "boom", "reason must be 'boom'"),
            other => panic!("expected reason atom 'boom', got {other:?}"),
        }
        // Stack is a non-empty proper list whose innermost frame names
        // try_catch_test:crash_capture_stack as the raise-site MFA. The
        // v0.4 placeholder regressed this to Nil; assert non-empty
        // explicitly so it cannot reappear silently.
        let head = match &elems[2].0 {
            Repr::Cons(pair) => &pair.0,
            Repr::Nil => panic!(
                "build_stacktrace produced an EMPTY list -- the v0.4 \
                 x_regs[0] = Nil placeholder has regressed"
            ),
            other => panic!("expected stack to be a cons list, got {other:?}"),
        };
        let frame = match &head.0 {
            Repr::Tuple(t) if t.len() == 4 => t,
            other => panic!("expected innermost frame as {{M,F,A,Loc}}, got {other:?}"),
        };
        match &frame[0].0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "try_catch_test",
                "innermost frame's module must be try_catch_test"
            ),
            other => panic!("expected module atom, got {other:?}"),
        }
        match &frame[1].0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "crash_capture_stack",
                "innermost frame's function must be crash_capture_stack"
            ),
            other => panic!("expected function atom, got {other:?}"),
        }
    }

    // undef_capture_stack/0: `try apply(nonexistent, missing_fn, [arg])
    // catch C:R:S -> {C,R,S} end` -- exercises undef raised from a missing
    // dispatch. OTP synthesises a top frame `{nonexistent, missing_fn,
    // [arg], _}` so callers like `logger_server:call_h` can pattern-match
    // `[{Module, Function, Args, _} | _]` against the undef stack to
    // detect "undefined callback" vs "callback genuinely crashed".
    //
    // This test pins DREAM's BEAM-compat on that synthesised top frame.
    #[test]
    fn fixture_undef_capture_stack_synthesises_missing_mfa_top_frame() {
        let result = run_fixture("try_catch_test", "undef_capture_stack", &[]).unwrap();
        let elems = match &result.0 {
            Repr::Tuple(e) if e.len() == 3 => e,
            other => panic!("expected 3-tuple {{C, R, S}}, got {other:?}"),
        };
        match &elems[0].0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "error", "class must be 'error'"),
            other => panic!("expected class atom 'error', got {other:?}"),
        }
        match &elems[1].0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "undef", "reason must be 'undef'"),
            other => panic!("expected reason atom 'undef', got {other:?}"),
        }
        let head = match &elems[2].0 {
            Repr::Cons(pair) => &pair.0,
            Repr::Nil => panic!("undef stack should not be empty"),
            other => panic!("expected stack to be a cons list, got {other:?}"),
        };
        let frame = match &head.0 {
            Repr::Tuple(t) if t.len() == 4 => t,
            other => panic!("expected top frame as {{M,F,A,Loc}}, got {other:?}"),
        };
        match &frame[0].0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "nonexistent",
                "top frame's module must be the missing-MFA module 'nonexistent', got {a:?}"
            ),
            other => panic!("expected module atom 'nonexistent', got {other:?}"),
        }
        match &frame[1].0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "missing_fn",
                "top frame's function must be the missing-MFA function 'missing_fn', got {a:?}"
            ),
            other => panic!("expected function atom 'missing_fn', got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // v0.4 A1c -- fun_call_test fixture exercises
    // -----------------------------------------------------------------------

    // make_fun/0: `F = fun() -> 42 end, F()` returns 42.
    // Exercises: make_fun3 (0 free vars) + call_fun arity 0.
    #[test]
    fn fixture_make_fun_returns_42() {
        let result = run_fixture("fun_call_test", "make_fun", &[]).unwrap();
        assert_eq!(result, Term::from(42i64), "make_fun/0 must return 42");
    }

    // make_fun_env/1: `F = fun() -> X + 1 end, F()` returns X+1.
    // Exercises: make_fun3 with 1 captured free variable + call_fun arity 0.
    #[test]
    fn fixture_make_fun_env_captures_and_increments() {
        let result = run_fixture("fun_call_test", "make_fun_env", &[Term::from(10i64)]).unwrap();
        assert_eq!(
            result,
            Term::from(11i64),
            "make_fun_env/1(10) must return 11"
        );
    }

    // call_local_fun/1: `F = fun(X) -> X * X end, F(N)` returns N*N.
    // Exercises: make_fun3 (1-arg closure, 0 free vars) + call_fun arity 1.
    #[test]
    fn fixture_call_local_fun_squares_argument() {
        let result = run_fixture("fun_call_test", "call_local_fun", &[Term::from(7i64)]).unwrap();
        assert_eq!(
            result,
            Term::from(49i64),
            "call_local_fun/1(7) must return 49"
        );
    }

    // compose/2: `F(V)` applies a fun to a value.
    // Exercises: call_fun2 via higher-order function argument.
    // We construct an anonymous fun that doubles the argument by passing
    // in a fun that doubles: compose(fun(X) -> X * 2 end, 5) = 10.
    // Since we can't easily pass funs from Rust test code, we test
    // compose by calling make_fun_env to build a closure and then
    // verifying call_fun2 dispatches correctly through compose.
    // For simplicity: run make_fun/0 result cannot be passed cross-test;
    // instead test that compose raises badfun when passed a non-fun.
    #[test]
    fn fixture_compose_raises_badfun_for_non_fun() {
        // compose/2 with a non-fun as the first argument: should raise badfun.
        let result = run_fixture(
            "fun_call_test",
            "compose",
            &[Term::from(42i64), Term::from(1i64)],
        );
        match result {
            Err(InterpError::Exception(exc)) => {
                // Should be error:{badfun, 42}.
                match &exc.value.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        match &elems[0].0 {
                            Repr::Atom(a) => assert_eq!(
                                a.atom().as_str(),
                                "badfun",
                                "exception reason tuple tag must be 'badfun'"
                            ),
                            other => panic!("expected badfun atom, got {other:?}"),
                        }
                        assert_eq!(elems[1], Term::from(42i64), "badfun payload must be 42");
                    }
                    other => panic!("expected {{badfun, 42}}, got {other:?}"),
                }
            }
            other => panic!("expected badfun exception, got {other:?}"),
        }
    }

    // apply_local/2: erlang:apply(Fun, Args) invokes Fun with Args.
    // Exercises: erlang:apply/2 BIF path.
    //
    // At v0.4, erlang:apply/2 is not in the BIF table (it dispatches as
    // call_ext_only / call_ext_last, which are unsupported external calls for
    // user-code modules). This test verifies the call fails gracefully
    // rather than silently producing a wrong result.
    // The apply opcode (i_apply in OTP) handles M:F/A; the erlang:apply/2 BIF
    // is a separate entry point that compiles to call_ext for erlang:apply/2.
    // Full erlang:apply/2 support lands when the BIF table gains an apply/2 entry.
    #[test]
    fn fixture_apply_local_raises_for_non_fun() {
        // erlang:apply(42, []) -- at v0.4, either raises an exception or
        // returns UnsupportedInstruction (erlang:apply/2 not in BIF table yet).
        let result = run_fixture(
            "fun_call_test",
            "apply_local",
            &[Term::from(42i64), Term(Repr::Nil)],
        );
        // Accept either a typed exception or an UnsupportedInstruction error:
        // both indicate the non-fun was rejected rather than silently producing
        // a wrong answer.
        assert!(
            matches!(
                result,
                Err(InterpError::Exception(_)) | Err(InterpError::UnsupportedInstruction { .. })
            ),
            "apply_local(42, []) must fail (exception or unsupported); got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // v0.4 A1d -- recv_marker_test fixture exercises
    // -----------------------------------------------------------------------

    // recv_with_timeout/0 -- loads and executes without a recv_marker opcode
    // error.  The function calls erlang:make_ref/0 (not yet in the BIF table
    // at v0.4), so it fails with UnsupportedInstruction{name:"call_ext"} --
    // proof that the recv_marker_reserve no-op ran successfully before the
    // call_ext hit the unimplemented BIF.  If recv_marker_reserve were still
    // an unsupported opcode, we would see IrError during load instead.
    #[test]
    fn fixture_recv_marker_reserve_is_a_noop_and_module_loads() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("recv_marker_test");
        // Load must succeed (no IrError::UnsupportedOpcode for recv_marker_*).
        let module = load_module(bytes, &atom_table, &bif_table);
        let func_name = atom_table.intern("recv_with_timeout").unwrap();
        // Execution drives the recv_marker_reserve/_bind/_use sequence
        // followed by a `receive ... after 0 -> timeout end` over an empty
        // mailbox -- the receive falls through to the `after 0` arm and
        // returns the atom `timeout`. Confirms the recv_marker_* opcodes
        // are no-ops (do not crash, do not corrupt the receive path).
        //
        // Pre-G1b this test asserted UnsupportedInstruction because
        // erlang:make_ref/0 was not in the BIF table; G1b's stdlib BIF
        // sweep made make_ref/0 callable, so the function now runs to
        // completion -- a stronger proof of the same invariant.
        let result = call_function(&module, func_name, &[], &bif_table);
        match result {
            Ok(term) => {
                let is_timeout = matches!(&term.0, Repr::Atom(a) if a.atom().as_str() == "timeout");
                assert!(
                    is_timeout,
                    "recv_with_timeout/0 must return the atom `timeout`; got {term:?}"
                );
            }
            other => panic!(
                "recv_with_timeout/0 must complete successfully with the timeout atom; got {other:?}"
            ),
        }
    }

    // Verify all four recv_marker_* opcodes lower without error.
    // This exercises recv_marker_bind, recv_marker_use, and recv_marker_clear
    // in addition to reserve -- they all appear in recv_marker_test.beam.
    // We confirm at the IR level that the module lowers cleanly.
    #[test]
    fn fixture_recv_marker_test_lowers_all_four_opcodes() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("recv_marker_test");
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        // If any recv_marker_* opcode were unsupported the load would panic
        // or return an error.  A clean load proves all four opcodes lower.
        let _module = load_module(bytes, &atom_table, &bif_table);
        // Reaching here without panic = all four recv_marker_* opcodes handled.
    }

    // badfun_raises/0: `try NotAFun() catch error:{badfun,_} -> badfun_caught end`
    // returns the atom `badfun_caught` after catching the error.
    // Exercises: call_fun raising badfun caught by try/catch.
    #[test]
    fn fixture_badfun_raises_caught_by_try() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("fun_call_test");
        let module = load_module(bytes, &atom_table, &bif_table);
        let func_name = atom_table.intern("badfun_raises").unwrap();
        let result = call_function(&module, func_name, &[], &bif_table).unwrap();
        let expected_idx = atom_table.intern("badfun_caught").unwrap();
        assert_eq!(
            result,
            Term(Repr::Atom(expected_idx)),
            "badfun_raises/0 must return the atom 'badfun_caught'"
        );
    }

    // -----------------------------------------------------------------------
    // B.8: erlang:apply/2 interpreter intercept
    //
    // `erlang:apply(Fun, Args)` expands the proper-list Args into registers
    // and dispatches the fun -- the runtime-arg-list form of call_fun. These
    // constructed-IR tests pin the happy path and the OTP error contracts:
    //   - non-proper-list Args -> error:badarg
    //   - first arg not a fun  -> error:badfun
    //   - fun arity mismatch   -> error:badarity
    //
    // OTP source: erts/emulator/beam/bif.c apply_2; beam_common.c apply /
    // call_fun handling.
    // -----------------------------------------------------------------------

    /// Build a module that exercises apply/2 against an intra-module closure.
    ///
    /// Layout:
    ///   ip 0: Label(1)              -- driver entry (caller of apply/2)
    ///   ip 1: CallExt erlang:apply/2 -- X[0]=Fun, X[1]=Args list
    ///   ip 2: Return                 -- return apply/2's result (X[0])
    ///   ip 3: Label(2)              -- closure body: identity, returns X[0]
    ///   ip 4: Return
    ///
    /// The closure carries `fun_label = 2` so apply/2 dispatches it intra-module.
    fn apply2_identity_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex, AtomIndex) {
        use dreamvm_ir::{ExtFunc, FunctionIr};
        let mod_name = atom_table.intern("apply2_test").unwrap();
        let fn_name = atom_table.intern("driver").unwrap();
        let erlang_atom = atom_table.intern("erlang").unwrap();
        let apply_atom = atom_table.intern("apply").unwrap();
        let closure_fn = atom_table.intern("-driver/0-fun-0-").unwrap();

        let dest = ExtFunc {
            module: erlang_atom,
            function: apply_atom,
            arity: 2,
        };
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt { arity: 2, dest },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        label_offsets.insert(Label(2), 3usize);
        let module = DreamModule::with_defaults(
            mod_name.clone(),
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        (module, mod_name, closure_fn)
    }

    /// `erlang:apply(Fun, [Arg])` on a 1-arity intra-module closure expands the
    /// list, binds X[0]=Arg, dispatches the closure body, and returns its result.
    #[test]
    fn apply2_dispatches_intra_module_closure() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let (module, mod_name, closure_fn) = apply2_identity_module(&atom_table);

        // Build a 1-arity closure whose body is the identity Return at Label(2).
        let closure = FunClosure {
            module: mod_name,
            function: closure_fn,
            arity: 1,
            fun_label: 2,
            env: vec![],
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        };
        let mut process = make_process();
        // X[0] = Fun; X[1] = [99] (proper list).
        process.x_regs[0] = Term::fun(closure);
        process.x_regs[1] = Term(Repr::Cons(Box::new((Term::from(99i64), Term(Repr::Nil)))));
        process.ip = 0;

        let result = run(&mut process, &module, &bif_table, None)
            .expect("apply/2 on a valid closure must succeed");
        assert_eq!(
            result,
            Term::from(99i64),
            "apply/2 must expand [99] and invoke the identity closure, yielding 99"
        );
    }

    /// `erlang:apply(Fun, NotAList)` raises error:badarg when Args is not a
    /// proper list (improper tail). OTP: bif.c apply_2 list-walk badarg.
    #[test]
    fn apply2_improper_args_list_raises_badarg() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let (module, mod_name, closure_fn) = apply2_identity_module(&atom_table);

        let closure = FunClosure {
            module: mod_name,
            function: closure_fn,
            arity: 1,
            fun_label: 2,
            env: vec![],
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        };
        let mut process = make_process();
        process.x_regs[0] = Term::fun(closure);
        // Improper list: [1 | 2] (tail is an integer, not nil).
        process.x_regs[1] = Term(Repr::Cons(Box::new((Term::from(1i64), Term::from(2i64)))));
        process.ip = 0;

        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "badarg"),
                    "expected error:badarg, got {:?}",
                    exc.value
                );
            }
            other => panic!("expected Exception(error:badarg), got {other:?}"),
        }
    }

    /// `erlang:apply(NotAFun, Args)` raises error:badfun when the first arg is
    /// not a fun. OTP raises badfun for a non-callable apply target.
    #[test]
    fn apply2_non_fun_raises_badfun() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let (module, _mod_name, _closure_fn) = apply2_identity_module(&atom_table);

        let mut process = make_process();
        // X[0] = 42 (not a fun); X[1] = [] (proper empty list).
        process.x_regs[0] = Term::from(42i64);
        process.x_regs[1] = Term(Repr::Nil);
        process.ip = 0;

        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                // Reason is {badfun, 42}.
                match &exc.value.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        assert!(
                            matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "badfun"),
                            "reason tag must be 'badfun'; got {:?}",
                            elems[0]
                        );
                        assert_eq!(elems[1], Term::from(42i64));
                    }
                    other => panic!("expected {{badfun, 42}}, got {other:?}"),
                }
            }
            other => panic!("expected Exception(error:{{badfun,_}}), got {other:?}"),
        }
    }

    /// `erlang:apply(Fun, Args)` raises error:badarity when the expanded arg
    /// count does not match the fun's arity. OTP carries {Fun, Args}.
    #[test]
    fn apply2_arity_mismatch_raises_badarity() {
        use dreamvm_error::Class;
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let (module, mod_name, closure_fn) = apply2_identity_module(&atom_table);

        // Fun expects arity 1, but we apply it to zero args.
        let closure = FunClosure {
            module: mod_name,
            function: closure_fn,
            arity: 1,
            fun_label: 2,
            env: vec![],
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        };
        let mut process = make_process();
        process.x_regs[0] = Term::fun(closure);
        process.x_regs[1] = Term(Repr::Nil); // [] -> arity 0
        process.ip = 0;

        let err = run(&mut process, &module, &bif_table, None).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                // Reason is {badarity, {Fun, Args}}.
                match &exc.value.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => {
                        assert!(
                            matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "badarity"),
                            "reason tag must be 'badarity'; got {:?}",
                            elems[0]
                        );
                    }
                    other => panic!("expected {{badarity, _}}, got {other:?}"),
                }
            }
            other => panic!("expected Exception(error:{{badarity,_}}), got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // B.4 follow-up: `Name ! Msg` (Instruction::Send) by registered name
    //
    // The raw send operator compiles to Instruction::Send. When the target is
    // an atom, OTP resolves it through the local name registry (do_send /
    // erts_whereis_name_to_id). A registered name delivers; an unregistered
    // local name is error:badarg (bif.c do_send returns SEND_BADARG, bif.c:2526).
    // -----------------------------------------------------------------------

    /// Build a one-instruction module containing just `Send` at ip 0.
    fn send_only_module(atom_table: &AtomTable) -> DreamModule {
        use dreamvm_ir::FunctionIr;
        let mod_name = atom_table.intern("send_test").unwrap();
        let fn_name = atom_table.intern("do_send").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: fn_name,
                arity: 0,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::Send,
                Instruction::Return,
            ],
            label_offsets,
        )
    }

    /// `Name ! Msg` to a registered name delivers the message to the registered
    /// pid and returns the message (the value of `Dest ! Msg` is `Msg`).
    #[test]
    fn send_by_registered_name_delivers() {
        use dreamvm_atom_table::AtomTable as AtTable;
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(AtTable::default());
        let module = send_only_module(&atom_table);
        let reg_name = atom_table.intern("worker").unwrap();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        // The running process (sender) and a separate target process.
        let sender_erl_pid = process_table.spawn(SpawnOpts::default());
        let target_erl_pid = process_table.spawn(SpawnOpts::default());
        process_table
            .register_name(reg_name.clone(), target_erl_pid.clone())
            .expect("register_name must succeed");

        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process = Process::new(Pid::new(sender_erl_pid));
        // X[0] = registered name atom; X[1] = the message.
        process.x_regs[0] = Term(Repr::Atom(reg_name));
        process.x_regs[1] = Term::from(7i64);
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = run(&mut process, &module, &bif_table, Some(&mut ctx))
            .expect("Name ! Msg to a registered name must succeed");
        assert_eq!(
            result,
            Term::from(7i64),
            "the value of `Dest ! Msg` is the message"
        );

        // The target's mailbox must hold the message.
        let target = process_table
            .get(&target_erl_pid)
            .expect("target process must exist");
        let msgs: Vec<Term> = target.mailbox.peek_all();
        assert_eq!(
            msgs.len(),
            1,
            "target must have received exactly one message"
        );
        assert_eq!(msgs[0], Term::from(7i64), "delivered message must be 7");
    }

    /// `Name ! Msg` to an unregistered local name raises error:badarg, matching
    /// OTP's SEND_BADARG (bif.c do_send, atom branch with no live process).
    #[test]
    fn send_by_unregistered_name_raises_badarg() {
        use dreamvm_atom_table::AtomTable as AtTable;
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_error::Class;
        use dreamvm_process::{ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(AtTable::default());
        let module = send_only_module(&atom_table);
        let unreg_name = atom_table.intern("nobody").unwrap();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let sender_erl_pid = process_table.spawn(SpawnOpts::default());

        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process = Process::new(Pid::new(sender_erl_pid));
        process.x_regs[0] = Term(Repr::Atom(unreg_name)); // never registered
        process.x_regs[1] = Term::from(1i64);
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let err = run(&mut process, &module, &bif_table, Some(&mut ctx)).unwrap_err();
        match err {
            InterpError::Exception(exc) => {
                assert_eq!(exc.class, Class::Error);
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "badarg"),
                    "expected error:badarg, got {:?}",
                    exc.value
                );
            }
            other => panic!("expected Exception(error:badarg), got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // B.9 -- signal-queue drain order at LoopRec (receive entry point)
    //
    // OTP invariant (erl_proc_sig_queue.c:7716, msg_instrs.tab:88):
    //   At `loop_rec__`, drain the middle signal queue BEFORE scanning the
    //   message mailbox. Signal-induced state changes (kill, EXIT-message
    //   injection, DOWN-message injection) must be visible before the first
    //   mailbox peek.
    //
    // DREAM mirrors this: `drain_signals` is called unconditionally at the top
    // of `Instruction::LoopRec` dispatch before the mailbox `peek_current`.
    //
    // These tests lock the ordering. The bytecode layout used by
    // `single_receive_module`:
    //
    //   ip=0  Label(1)                               -- no-op (loop top)
    //   ip=1  LoopRec { fail: Label(2), dst: X(0) }  -- drain, then peek
    //   ip=2  RemoveMessage                           -- consume current msg
    //   ip=3  Return                                  -- return X(0)
    //   ip=4  Label(2)                                -- no-op
    //   ip=5  Wait { start: Label(1) }                -- park (WaitingForMessage)
    // -----------------------------------------------------------------------

    fn single_receive_module() -> DreamModule {
        let atom_table = make_atom_table();
        let name = atom_table.intern("recv_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize); // loop top
        label_offsets.insert(Label(2), 4usize); // wait label
        DreamModule::with_defaults(
            name,
            Vec::new(),
            vec![
                Instruction::Label { n: 1 }, // ip 0
                Instruction::LoopRec {
                    // ip 1
                    fail: Label(2),
                    dst: Register::X(0),
                },
                Instruction::RemoveMessage,            // ip 2
                Instruction::Return,                   // ip 3
                Instruction::Label { n: 2 },           // ip 4
                Instruction::Wait { start: Label(1) }, // ip 5
            ],
            label_offsets,
        )
    }

    /// Construct a synthetic Pid for use as a signal sender in B.9 tests.
    fn make_signal_sender_pid() -> dreamvm_term::Pid {
        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 42, 0, 0))
    }

    /// Construct a synthetic monitor reference for use in B.9 tests.
    fn make_monitor_ref() -> erly_symbols::Ref {
        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        erly_symbols::Ref::new(node, 0, &[1]).expect("valid ref")
    }

    /// A Kill signal in the signal queue kills the process at `LoopRec` BEFORE
    /// it can observe a waiting user message.
    ///
    /// OTP: `kill` bypasses `trap_exit`; the process terminates as soon as
    /// signals are drained at the `loop_rec__` entry point.
    ///
    /// If the drain happened AFTER the mailbox scan the process would match the
    /// user message and return it. The Kill-induced Exception proves drain came
    /// first.
    #[test]
    fn signal_kill_preempts_mailbox_at_loop_rec() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_error::Class;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let module = single_receive_module();
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        // trap_exit remains false (default): kill bypasses it regardless.

        // Pre-load a user message into the mailbox.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.push_with_token(Term::from(99i64), None);
        }

        // Pre-load a Kill signal into the signal queue.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.push_signal(Signal::Exit {
                from: make_signal_sender_pid(),
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
            });
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        );

        // Kill must terminate the process as an Exception, NOT return user msg 99.
        match result {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(
                    exc.class,
                    Class::Exit,
                    "Kill signal must surface as an exit-class exception; got {:?}",
                    exc.class
                );
            }
            Ok(term) => panic!(
                "Kill signal must preempt the mailbox message; \
                 got Ok({term:?}) instead of an Exception"
            ),
            Err(other) => panic!("Kill signal must surface as Exception(exit), not {other:?}"),
        }
    }

    /// An abnormal exit signal kills a non-trapping process with the SIGNAL'S
    /// reason, not a hardcoded `killed`.
    ///
    /// `exit(Pid, die)` to a non-trapping process must terminate it with
    /// reason `die`. OTP preserves `xsigd->reason` through
    /// `erts_set_self_exiting` and only rewrites the `kill` reason to
    /// `killed` (`erl_proc_sig_queue.c:4768-4779`). Linked processes and
    /// monitors observe the real reason; mislabelling every signal death as
    /// `killed` would corrupt that propagation.
    #[test]
    fn abnormal_exit_signal_preserves_reason_not_killed() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_error::Class;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let die_idx = atom_table.intern("die").expect("intern die");
        let killed_idx = atom_table.intern("killed").expect("intern killed");
        let module = single_receive_module();
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        // trap_exit remains false (default): an abnormal exit kills the process.

        // Queue an abnormal exit signal carrying the atom `die`.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.push_signal(Signal::Exit {
                from: make_signal_sender_pid(),
                reason: ExitReason::Abnormal(Term(Repr::Atom(die_idx.clone()))),
                link_exit: false,
                normal_kills: false,
            });
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        );

        match result {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(exc.class, Class::Exit, "abnormal exit is exit-class");
                assert_eq!(
                    exc.value,
                    Term(Repr::Atom(die_idx)),
                    "exit reason must be the signal's reason `die`, not `killed`"
                );
                assert_ne!(
                    exc.value,
                    Term(Repr::Atom(killed_idx)),
                    "must not hardcode `killed` for non-kill abnormal exits"
                );
            }
            Ok(term) => panic!("abnormal exit must kill the process; got Ok({term:?})"),
            Err(other) => panic!("abnormal exit must surface as Exception(exit), not {other:?}"),
        }
    }

    /// A `Signal::Down` with an empty mailbox: `LoopRec` drains the signal
    /// FIRST, injecting `{'DOWN', Ref, process, Pid, Reason}` into the
    /// mailbox, THEN the scan finds it and returns it.
    ///
    /// Without drain-before-scan the empty mailbox scan would yield
    /// `WaitingForMessage`. A successful return proves the drain happened first.
    ///
    /// OTP: `erts_proc_sig_receive_helper` (erl_proc_sig_queue.c:7716) is
    /// called unconditionally at `loop_rec__` before the inner-queue scan.
    #[test]
    fn signal_down_drained_before_mailbox_scan_at_loop_rec() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, Signal, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let module = single_receive_module();
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());

        let sender_pid = make_signal_sender_pid();
        let mon_ref = make_monitor_ref();
        let reason = Term::from(42i64);

        // Mailbox is EMPTY. Only a Down signal is pending.
        //
        // Audit B1 (2026-06-04): the interp `Signal::Down` arm now gates on
        // `monitors_out[ref]` being present (OTP `handle_monitor_down`
        // semantics). Set up the origin record here so the synthetic
        // Down signal survives the gate; in production this record is
        // populated by `monitor/2` at the BIF surface.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.monitors_out
                .insert(mon_ref.clone(), sender_pid.inner().clone());
            proc.push_signal(Signal::Down {
                ref_id: mon_ref.clone(),
                pid: sender_pid.clone(),
                reason: reason.clone(),
            });
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        )
        .expect("DOWN signal drained at LoopRec must inject a mailbox message and return it");

        // Result must be {'DOWN', Ref, process, Pid, 42}.
        match &result.0 {
            Repr::Tuple(elems) if elems.len() == 5 => {
                assert!(
                    matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "DOWN"),
                    "element 0 must be 'DOWN'; got {:?}",
                    elems[0]
                );
                assert!(
                    matches!(&elems[1].0, Repr::Ref(_)),
                    "element 1 must be a Ref; got {:?}",
                    elems[1]
                );
                assert!(
                    matches!(&elems[2].0, Repr::Atom(a) if a.atom().as_str() == "process"),
                    "element 2 must be 'process'; got {:?}",
                    elems[2]
                );
                assert!(
                    matches!(&elems[3].0, Repr::Pid(p) if p == &sender_pid),
                    "element 3 must be the sender Pid; got {:?}",
                    elems[3]
                );
                assert_eq!(elems[4], reason, "element 4 must be the reason 42");
            }
            other => panic!("expected 5-tuple {{'DOWN', Ref, process, Pid, 42}}; got {other:?}"),
        }
    }

    /// With `trap_exit = true`, an Exit signal (abnormal reason 99) and a prior
    /// user message (1) both pending: `LoopRec` drains the Exit signal, which
    /// appends `{'EXIT', From, 99}` to the mailbox BEFORE the scan. The scan
    /// starts from the save point (beginning), so the original user message (1)
    /// comes out first and the EXIT message second.
    ///
    /// This verifies both:
    ///   (a) drain ran before the scan, and
    ///   (b) signal messages are appended, not prepended.
    ///
    /// The module collects two messages: first into X(0) (returned), second
    /// into X(1) (inspected after the call).
    #[test]
    fn signal_exit_trap_appended_after_existing_mailbox_message() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SignalDispatch, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        // Two-receive module:
        //   ip=0  Label(1)
        //   ip=1  LoopRec { fail: Label(2), dst: X(0) }  -- first receive
        //   ip=2  RemoveMessage
        //   ip=3  Label(3)
        //   ip=4  LoopRec { fail: Label(4), dst: X(1) }  -- second receive
        //   ip=5  RemoveMessage
        //   ip=6  Return                                  -- returns X(0)
        //   ip=7  Label(2)
        //   ip=8  Wait { start: Label(1) }                -- park on first
        //   ip=9  Label(4)
        //   ip=10 Wait { start: Label(3) }                -- park on second
        let mod_name = atom_table.intern("two_recv_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        label_offsets.insert(Label(2), 7usize);
        label_offsets.insert(Label(3), 3usize);
        label_offsets.insert(Label(4), 9usize);
        let module = DreamModule::with_defaults(
            mod_name,
            Vec::new(),
            vec![
                Instruction::Label { n: 1 }, // ip 0
                Instruction::LoopRec {
                    fail: Label(2),
                    dst: Register::X(0),
                }, // ip 1
                Instruction::RemoveMessage,  // ip 2
                Instruction::Label { n: 3 }, // ip 3
                Instruction::LoopRec {
                    fail: Label(4),
                    dst: Register::X(1),
                }, // ip 4
                Instruction::RemoveMessage,  // ip 5
                Instruction::Return,         // ip 6
                Instruction::Label { n: 2 }, // ip 7
                Instruction::Wait { start: Label(1) }, // ip 8
                Instruction::Label { n: 4 }, // ip 9
                Instruction::Wait { start: Label(3) }, // ip 10
            ],
            label_offsets,
        );

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());

        // Enable trap_exit so the Exit signal becomes a mailbox message.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            SignalDispatch::process_flag_trap_exit(proc, true);
        }

        // Push a user message first (already in mailbox before LoopRec).
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.push_with_token(Term::from(1i64), None);
        }

        // Queue an Exit signal with abnormal reason 99.
        let sender = make_signal_sender_pid();
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            proc.push_signal(Signal::Exit {
                from: sender.clone(),
                reason: ExitReason::Abnormal(Term::from(99i64)),
                link_exit: false,
                normal_kills: false,
            });
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        // Return value is X(0) -- the first message received.
        let first = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        )
        .expect("two-receive module must succeed");

        assert_eq!(
            first,
            Term::from(1i64),
            "user message must be received before the EXIT message; got {first:?}"
        );

        // X(1) holds the second message -- {'EXIT', Pid, 99}.
        let second = process.x_regs[1].clone();
        match &second.0 {
            Repr::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "EXIT"),
                    "second message tag must be 'EXIT'; got {:?}",
                    elems[0]
                );
                assert!(
                    matches!(&elems[1].0, Repr::Pid(p) if p == &sender),
                    "EXIT From must match sender; got {:?}",
                    elems[1]
                );
                assert_eq!(elems[2], Term::from(99i64), "EXIT reason must be 99");
            }
            other => panic!("expected {{'EXIT', Pid, 99}}; got {other:?}"),
        }
    }

    /// A link-propagated exit (`link_exit = true`) drains with the link
    /// removed from the receiver's link set, matching OTP
    /// `erl_proc_sig_queue.c:4714` (`erts_link_tree_delete`).  A direct
    /// `exit/2` (`link_exit = false`) leaves the link intact.
    ///
    /// The receiver traps exits so the abnormal exit becomes a mailbox
    /// message rather than killing it, letting the drain run to completion
    /// and the link state be inspected afterwards.
    #[test]
    fn link_exit_removes_link_direct_exit_keeps_it() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SignalDispatch, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        // Single-receive module: drain signals at LoopRec, then receive the
        // resulting EXIT mailbox message and return it.
        //   ip=0  Label(1)
        //   ip=1  LoopRec { fail: Label(2), dst: X(0) }
        //   ip=2  RemoveMessage
        //   ip=3  Return
        //   ip=4  Label(2)
        //   ip=5  Wait { start: Label(1) }
        let mod_name = atom_table.intern("link_exit_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        label_offsets.insert(Label(2), 4usize);
        let module = DreamModule::with_defaults(
            mod_name,
            Vec::new(),
            vec![
                Instruction::Label { n: 1 },
                Instruction::LoopRec {
                    fail: Label(2),
                    dst: Register::X(0),
                },
                Instruction::RemoveMessage,
                Instruction::Return,
                Instruction::Label { n: 2 },
                Instruction::Wait { start: Label(1) },
            ],
            label_offsets,
        );

        // Helper: spawn a trap_exit process with `sender` already in its link
        // set, queue an Exit signal with the given `link_exit`, run it, and
        // report whether the link survived.
        let run = |link_exit: bool| -> bool {
            let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
            let caller_erl_pid = process_table.spawn(SpawnOpts::default());
            let sender = make_signal_sender_pid();

            if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
                SignalDispatch::process_flag_trap_exit(proc, true);
                proc.links.insert(sender.inner().clone());
                proc.push_signal(Signal::Exit {
                    from: sender.clone(),
                    reason: ExitReason::Abnormal(Term::from(7i64)),
                    link_exit,
                    normal_kills: false,
                });
            }

            let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid.clone()));
            process.ip = 0;

            let mut ctx =
                ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

            dispatch_loop::<LatencyPolicy>(
                &mut process,
                &module,
                &bif_table,
                Some(&mut ctx),
                false,
            )
            .expect("trap_exit process must survive an abnormal exit");

            ctx.table
                .get(&caller_erl_pid)
                .expect("process alive")
                .links
                .contains(sender.inner())
        };

        assert!(
            !run(true),
            "link-propagated exit (link_exit=true) must remove the link"
        );
        assert!(
            run(false),
            "direct exit/2 (link_exit=false) must leave the link intact"
        );
    }

    /// A link-propagated Exit (`link_exit = true`) whose `from` pid is NOT in
    /// the receiver's link set has no effect: the receiver is neither
    /// terminated nor sent an `{'EXIT', From, Reason}` message.
    ///
    /// OTP `handle_exit_signal` for `op == ERTS_SIG_Q_OP_EXIT_LINKED` looks the
    /// link up (`erts_link_tree_lookup`) and, when it is absent, sets
    /// `ignore = destroy = !0` (`erl_proc_sig_queue.c:4674-4682`). The `ignore`
    /// flag short-circuits both the trap-message conversion and the
    /// termination arms, so a stale link death is dropped silently. A direct
    /// `exit/2` (`op == ERTS_SIG_Q_OP_EXIT`) never consults the link set and is
    /// covered by the composition matrix below.
    ///
    /// The receiver does NOT trap exits, so were the signal acted on it would
    /// terminate with the abnormal reason; instead it parks on its empty
    /// mailbox (`WaitingForMessage`), proving the signal was dropped.
    #[test]
    fn link_exit_for_absent_link_is_dropped() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let module = single_receive_module();
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let sender = make_signal_sender_pid();

        // Receiver does NOT trap exits and has an EMPTY link set: `sender` is
        // not linked. Queue a link-propagated abnormal exit from it.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            assert!(
                !proc.links.contains(sender.inner()),
                "precondition: sender must not be in the receiver's link set"
            );
            proc.push_signal(Signal::Exit {
                from: sender.clone(),
                reason: ExitReason::Abnormal(Term::from(7i64)),
                link_exit: true,
                normal_kills: false,
            });
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid.clone()));
        process.ip = 0;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

        let result = dispatch_loop::<LatencyPolicy>(
            &mut process,
            &module,
            &bif_table,
            Some(&mut ctx),
            false,
        );

        // Dropped signal: the process survives and parks waiting on its empty
        // mailbox. It must NOT terminate (no exit-class Exception).
        assert!(
            matches!(result, Err(InterpError::WaitingForMessage { .. })),
            "stale link death must be dropped: receiver should park waiting, got {result:?}"
        );

        // And no `{'EXIT', ...}` message should have been delivered.
        let mailbox_len = ctx
            .table
            .get(&caller_erl_pid)
            .expect("process alive")
            .mailbox
            .len();
        assert_eq!(
            mailbox_len, 0,
            "stale link death must not deliver an EXIT message"
        );
    }

    // -----------------------------------------------------------------------
    // Consolidated exit-signal composition matrix (#65)
    //
    // `drain_signals` composes four independently-authored concerns:
    //   - `link_exit`   -- direct `exit/2` (false, `op == ERTS_SIG_Q_OP_EXIT`)
    //                       vs link/DOP_EXIT propagation (true, `EXIT_LINKED`).
    //   - `normal_kills` -- the `exit(self(), normal)` self-exit quirk
    //                       (`ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`).
    //   - `reason.is_kill()` + `reason.term_clone()` -- the kill->killed rewrite
    //                       guarded by `op == EXIT` only.
    //   - `trap_exit`   -- the conversion-to-message guard.
    //
    // Each cell asserts the OTP-faithful outcome so a future edit to ANY one
    // branch cannot silently regress another. OTP reference:
    // `erl_proc_sig_queue.c` `handle_exit_signal` lines 4738-4769:
    //
    //   if ((op != EXIT || reason != kill) && trap_exit)  -> message
    //   else if (reason == normal && !NORMAL_KILLS)        -> ignore
    //   else { terminate; if (op == EXIT && reason == kill) reason = killed }
    //
    // and `bif.c` `send_exit_signal_bif` (`exit2_suicide` sets NORMAL_KILLS for
    // a self-directed `exit/2` when `reason == kill || !trap_exit`).
    // -----------------------------------------------------------------------

    /// The reason flavour for a matrix cell.
    #[derive(Clone, Copy)]
    enum MatrixReason {
        Normal,
        Kill,
        Abnormal,
    }

    /// The OTP-faithful outcome a cell must produce.
    enum MatrixOutcome {
        /// Process terminates; exit reason is the named atom.
        Terminates(&'static str),
        /// `{'EXIT', From, <atom>}` is delivered to the mailbox (the receive
        /// in `single_receive_module` returns it).
        MailboxExit(&'static str),
        /// Signal silently consumed; the process parks on its empty mailbox.
        Noop,
    }

    /// Sweep {direct exit/2 vs link-propagated} x {normal/kill/abnormal} x
    /// {trap_exit} and assert the composed `drain_signals` outcome per cell.
    ///
    /// The `abnormal` reason is the atom `boom`; the killed/kill/normal atoms
    /// are interned for comparison. `normal_kills` is set only for the
    /// self-directed `exit/2` quirk, which exists exclusively on the direct
    /// (`link_exit = false`) path -- a link-propagated `normal` never carries
    /// it, matching OTP (`exit2_suicide` requires `c_p->common.id == id`).
    #[test]
    fn exit_signal_composition_matrix() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_error::Class;
        use dreamvm_process::{ExitReason, ProcessTable, Signal, SignalDispatch, SpawnOpts};
        use std::sync::Arc;

        // (link_exit, reason, trap_exit, normal_kills, expected)
        let cells: &[(bool, MatrixReason, bool, bool, MatrixOutcome)] = &[
            // --- direct exit/2 (link_exit = false, op == EXIT) ---
            // normal, not trapping, no self-quirk: silently consumed.
            (
                false,
                MatrixReason::Normal,
                false,
                false,
                MatrixOutcome::Noop,
            ),
            // exit(self(), normal) self-quirk on a non-trapping process: dies
            // with reason `normal` (NORMAL_KILLS set).
            (
                false,
                MatrixReason::Normal,
                false,
                true,
                MatrixOutcome::Terminates("normal"),
            ),
            // normal, trapping: {'EXIT', From, normal} message.
            (
                false,
                MatrixReason::Normal,
                true,
                false,
                MatrixOutcome::MailboxExit("normal"),
            ),
            // kill, not trapping: dies as `killed` (kill->killed rewrite).
            (
                false,
                MatrixReason::Kill,
                false,
                false,
                MatrixOutcome::Terminates("killed"),
            ),
            // kill, trapping: untrappable -- still dies as `killed` (the trap
            // guard `op != EXIT || reason != kill` is false here).
            (
                false,
                MatrixReason::Kill,
                true,
                false,
                MatrixOutcome::Terminates("killed"),
            ),
            // abnormal, not trapping: dies with the real reason.
            (
                false,
                MatrixReason::Abnormal,
                false,
                false,
                MatrixOutcome::Terminates("boom"),
            ),
            // abnormal, trapping: {'EXIT', From, boom} message.
            (
                false,
                MatrixReason::Abnormal,
                true,
                false,
                MatrixOutcome::MailboxExit("boom"),
            ),
            // --- link-propagated (link_exit = true, op == EXIT_LINKED) ---
            // normal, not trapping: silently consumed (no NORMAL_KILLS).
            (
                true,
                MatrixReason::Normal,
                false,
                false,
                MatrixOutcome::Noop,
            ),
            // normal, trapping: {'EXIT', From, normal} message.
            (
                true,
                MatrixReason::Normal,
                true,
                false,
                MatrixOutcome::MailboxExit("normal"),
            ),
            // kill, not trapping: dies with reason `kill` (NOT `killed` -- the
            // rewrite is gated on op == EXIT, and this is EXIT_LINKED).
            (
                true,
                MatrixReason::Kill,
                false,
                false,
                MatrixOutcome::Terminates("kill"),
            ),
            // kill, trapping: trappable here -- {'EXIT', From, kill} message
            // (the trap guard `op != EXIT` is true for EXIT_LINKED).
            (
                true,
                MatrixReason::Kill,
                true,
                false,
                MatrixOutcome::MailboxExit("kill"),
            ),
            // abnormal, not trapping: dies with the real reason.
            (
                true,
                MatrixReason::Abnormal,
                false,
                false,
                MatrixOutcome::Terminates("boom"),
            ),
            // abnormal, trapping: {'EXIT', From, boom} message.
            (
                true,
                MatrixReason::Abnormal,
                true,
                false,
                MatrixOutcome::MailboxExit("boom"),
            ),
        ];

        for (idx, (link_exit, reason_kind, trap_exit, normal_kills, expected)) in
            cells.iter().enumerate()
        {
            let atom_table = Arc::new(make_atom_table());
            let boom_idx = atom_table.intern("boom").expect("intern boom");
            let module = single_receive_module();
            let bif_table = BifTable::new();
            let process_bif_table = ProcessBifTable::new();

            let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
            let caller_erl_pid = process_table.spawn(SpawnOpts::default());
            let sender = make_signal_sender_pid();

            let reason = match reason_kind {
                MatrixReason::Normal => ExitReason::Normal,
                MatrixReason::Kill => ExitReason::Kill,
                MatrixReason::Abnormal => ExitReason::Abnormal(Term(Repr::Atom(boom_idx.clone()))),
            };

            if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
                if *trap_exit {
                    SignalDispatch::process_flag_trap_exit(proc, true);
                }
                // A link-propagated exit is only acted on when the link is
                // present in the receiver's set (OTP looks it up and ignores
                // the signal if absent). These cells exercise the active-link
                // path, so install the link before queuing the signal.
                if *link_exit {
                    proc.links.insert(sender.inner().clone());
                }
                proc.push_signal(Signal::Exit {
                    from: sender.clone(),
                    reason,
                    link_exit: *link_exit,
                    normal_kills: *normal_kills,
                });
            }

            let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
            process.ip = 0;

            let mut ctx =
                ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);

            let result = dispatch_loop::<LatencyPolicy>(
                &mut process,
                &module,
                &bif_table,
                Some(&mut ctx),
                false,
            );

            let label = format!(
                "cell {idx}: link_exit={link_exit} reason={} trap_exit={trap_exit} \
                 normal_kills={normal_kills}",
                match reason_kind {
                    MatrixReason::Normal => "normal",
                    MatrixReason::Kill => "kill",
                    MatrixReason::Abnormal => "boom",
                }
            );

            match expected {
                MatrixOutcome::Terminates(want) => {
                    let want_idx = atom_table.intern(want).expect("intern reason");
                    match result {
                        Err(InterpError::Exception(exc)) => {
                            assert_eq!(exc.class, Class::Exit, "{label}: must be exit-class");
                            assert_eq!(
                                exc.value,
                                Term(Repr::Atom(want_idx)),
                                "{label}: exit reason must be `{want}`"
                            );
                        }
                        other => panic!("{label}: expected terminate with `{want}`, got {other:?}"),
                    }
                }
                MatrixOutcome::MailboxExit(want) => {
                    let want_idx = atom_table.intern(want).expect("intern reason");
                    let got = result.unwrap_or_else(|e| {
                        panic!("{label}: expected {{'EXIT',From,{want}}} message, got Err({e:?})")
                    });
                    match &got.0 {
                        Repr::Tuple(elems) if elems.len() == 3 => {
                            assert!(
                                matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "EXIT"),
                                "{label}: tag must be 'EXIT'; got {:?}",
                                elems[0]
                            );
                            assert!(
                                matches!(&elems[1].0, Repr::Pid(p) if p == &sender),
                                "{label}: From must be the sender; got {:?}",
                                elems[1]
                            );
                            assert_eq!(
                                elems[2],
                                Term(Repr::Atom(want_idx)),
                                "{label}: EXIT reason must be `{want}`"
                            );
                        }
                        other => panic!("{label}: expected {{'EXIT',From,{want}}}; got {other:?}"),
                    }
                }
                MatrixOutcome::Noop => match result {
                    Err(InterpError::WaitingForMessage { .. }) => {}
                    other => panic!(
                        "{label}: signal must be silently consumed (process parks on empty \
                         mailbox), got {other:?}"
                    ),
                },
            }
        }
    }

    // -----------------------------------------------------------------------
    // A4 -- wait_timeout timeout-value classification.
    //
    // OTP `wait.src` (`emu/msg_instrs.tab`): with an empty mailbox,
    //   - `infinity`        -> park forever (no timer): WaitingForMessage;
    //   - integer `N > 0`   -> arm a receive-after timer: WaitingForTimeout;
    //   - integer `0`       -> fall through to the `timeout` opcode (no park);
    //   - other             -> error:timeout_value (EXC_TIMEOUT_VALUE).
    // -----------------------------------------------------------------------

    /// A `wait_timeout {start, <timeout operand>}` module. ip layout:
    ///   ip 0  Label(1)                       -- LoopRec head (resume on msg)
    ///   ip 1  WaitTimeout { start, timeout }  -- the opcode under test
    ///   ip 2  Timeout                         -- the `after` resume point
    ///   ip 3  Move ok -> X0 ; Return          -- after-clause body
    fn wait_timeout_module(atom_table: &AtomTable, timeout: Operand) -> DreamModule {
        use dreamvm_ir::FunctionIr;
        let name = atom_table.intern("wt_test").unwrap();
        let ok = atom_table.intern("ok").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        DreamModule::with_defaults(
            name,
            vec![FunctionIr {
                name: atom_table.intern("run").unwrap(),
                arity: 0,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::WaitTimeout {
                    start: Label(1),
                    timeout,
                },
                Instruction::Timeout,
                Instruction::Move {
                    src: Operand::Literal(Term(Repr::Atom(ok))),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ],
            label_offsets,
        )
    }

    /// Drive `wait_timeout_module` through one slot against an empty mailbox.
    fn run_wait_timeout(timeout: Operand) -> Result<Term, InterpError> {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let atom_table = Arc::new(make_atom_table());
        let module = wait_timeout_module(&atom_table, timeout);
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid));
        process.ip = 0;
        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        dispatch_loop::<LatencyPolicy>(&mut process, &module, &bif_table, Some(&mut ctx), false)
    }

    #[test]
    fn wait_timeout_infinity_parks_without_timer() {
        let atom_table = make_atom_table();
        let infinity = atom_table.intern("infinity").unwrap();
        match run_wait_timeout(Operand::Literal(Term(Repr::Atom(infinity)))) {
            Err(InterpError::WaitingForMessage { resume_ip }) => {
                assert_eq!(resume_ip, 0, "infinity must park at the LoopRec head");
            }
            other => panic!("`after infinity` must park (WaitingForMessage), got {other:?}"),
        }
    }

    #[test]
    fn wait_timeout_positive_arms_receive_timer() {
        match run_wait_timeout(Operand::Literal(Term::from(50i64))) {
            Err(InterpError::WaitingForTimeout {
                resume_ip,
                timeout_ip,
                timeout_ms,
            }) => {
                assert_eq!(resume_ip, 0, "message wakeup resumes at LoopRec (ip 0)");
                assert_eq!(
                    timeout_ip, 2,
                    "timeout wakeup resumes at the `timeout` opcode (ip 2)"
                );
                assert_eq!(timeout_ms, 50, "relative timeout must be carried verbatim");
            }
            other => panic!("`after 50` must arm a timer (WaitingForTimeout), got {other:?}"),
        }
    }

    #[test]
    fn wait_timeout_zero_runs_after_clause_immediately() {
        // `after 0` does not park: it falls through to `timeout` and runs the
        // after-clause body, returning `ok`.
        match run_wait_timeout(Operand::Literal(Term::from(0i64))) {
            Ok(v) => assert!(
                matches!(&v.0, Repr::Atom(a) if a.atom().as_str() == "ok"),
                "`after 0` must run the after-clause and return ok, got {v:?}"
            ),
            other => panic!("`after 0` must not park, got {other:?}"),
        }
    }

    #[test]
    fn wait_timeout_negative_raises_timeout_value() {
        use dreamvm_error::Class;
        match run_wait_timeout(Operand::Literal(Term::from(-1i64))) {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(exc.class, Class::Error);
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "timeout_value"),
                    "negative timeout must raise error:timeout_value, got {:?}",
                    exc.value
                );
            }
            other => panic!("`after -1` must raise error:timeout_value, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Float-arithmetic family (v0.5 A3): fconv / fmove / fadd / fsub / fmul /
    // fdiv / fnegate + the per-op finite-check badarith model.
    //
    // The float_arith fixture's arity-taking functions defeat constant folding
    // (their operands come from registers), so these tests drive the real
    // float-opcode sequence and the float-register bank. See
    // sources/float_arith.erl and the float_arith oracle block.
    // -----------------------------------------------------------------------

    /// Assert a float-fixture function returns the atom `true`.
    fn assert_float_true(function: &str, args: &[Term]) {
        let result = run_fixture("float_arith", function, args)
            .unwrap_or_else(|e| panic!("{function} must run: {e:?}"));
        assert!(
            matches!(&result.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "{function}{args:?} must return true, got {result:?}"
        );
    }

    /// Assert a float-fixture function raises `error:badarith`.
    fn assert_float_badarith(function: &str, args: &[Term]) {
        match run_fixture("float_arith", function, args) {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(
                    exc.class,
                    dreamvm_error::Class::Error,
                    "{function} must be error class"
                );
                assert!(
                    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == "badarith"),
                    "{function}{args:?} must raise error:badarith, got reason {:?}",
                    exc.value
                );
            }
            other => panic!("{function}{args:?} must raise error:badarith, got {other:?}"),
        }
    }

    #[test]
    fn float_fadd_drives_fconv_and_fadd() {
        // (2 + 0.0) + (3 + 0.0) =:= 5.0 -- fconv x2, fadd, =:=.
        assert_float_true("fadd_args", &[Term::from(2i64), Term::from(3i64)]);
    }

    #[test]
    fn float_fsub_drives_fsub() {
        assert_float_true("fsub_args", &[Term::from(7i64), Term::from(2i64)]);
    }

    #[test]
    fn float_fmul_drives_fmul() {
        assert_float_true("fmul_args", &[Term::from(2i64), Term::from(3i64)]);
    }

    #[test]
    fn float_fdiv_drives_fdiv() {
        assert_float_true("fdiv_args", &[Term::from(7i64), Term::from(2i64)]);
    }

    #[test]
    fn float_fnegate_drives_fnegate() {
        // -(5 + 0.0) =:= -5.0 -- exercises the fnegate opcode.
        assert_float_true("fneg_arg", &[Term::from(5i64)]);
    }

    #[test]
    fn float_fconv_of_integer() {
        // (7 + 0.0) =:= 7.0 -- fconv coerces the integer argument to a double.
        assert_float_true("fconv_int", &[Term::from(7i64)]);
    }

    #[test]
    fn float_mixed_int_and_float_arithmetic() {
        // (3 * 2.0) + (4 + 0.0) =:= 10.0 -- fconv + fmul + fadd against a
        // float literal loaded with fmove.
        assert_float_true("fmixed", &[Term::from(3i64), Term::from(4i64)]);
    }

    #[test]
    fn float_div_by_zero_raises_badarith_not_inf() {
        // (1 + 0.0) / (0 + 0.0): OTP traps the non-finite result as badarith;
        // DREAM must do the same, NOT return an IEEE infinity.
        assert_float_badarith("fdiv_zero_args", &[Term::from(1i64), Term::from(0i64)]);
    }

    #[test]
    fn float_overflow_raises_badarith_not_inf() {
        // (1 * 1.0e308) * (1 * 1.0e308) overflows to +inf -> badarith.
        assert_float_badarith("foverflow", &[Term::from(1i64), Term::from(1i64)]);
    }

    #[test]
    fn float_register_bank_grows_on_demand() {
        // A fresh process has an empty float-register bank; writing FR2 grows
        // it to 3 slots, zero-filling FR0/FR1.
        let mut process = Process::new(test_pid());
        assert!(process.fr_regs.is_empty());
        write_freg(&mut process, FReg(2), 3.5);
        assert_eq!(process.fr_regs.len(), 3);
        assert_eq!(read_freg(&process, FReg(0)), 0.0);
        assert_eq!(read_freg(&process, FReg(2)), 3.5);
    }

    #[test]
    fn float_of_term_rejects_non_number() {
        // fconv of a non-number raises badarith; the coercion helper returns
        // None for it.
        assert_eq!(float_of_term(&Term::from(7i64)), Some(7.0));
        assert_eq!(float_of_term(&Term::from(2.5f64)), Some(2.5));
        assert_eq!(float_of_term(&Term::nil()), None);
    }

    // -----------------------------------------------------------------------
    // K3: per-BIF reduction cost charging
    // -----------------------------------------------------------------------

    /// A BIF body returning a constant; used to register a known-cost ext BIF.
    fn bif_returns_ok(_args: &[Term]) -> Result<BifReturn, dreamvm_error::Exception> {
        Ok(BifReturn::Term(Term::atom(
            erly_symbols::Atom::from_utf8(b"ok").expect("atom"),
        )))
    }

    /// K3: a BIF's declared reduction cost is charged to `fcalls` on dispatch.
    ///
    /// Before K1/K3 a `BifTable::dispatch` BIF cost only the single reduction of
    /// the `CallExt` opcode regardless of its declared cost, so a heavy BIF
    /// (e.g. `ets:select` over a large table) never paced the scheduler. This
    /// registers an ext BIF with a known cost, calls it through the dispatch
    /// loop, and asserts `fcalls` dropped by the CallExt's own cost plus the
    /// BIF's declared cost.
    #[test]
    fn bif_cost_is_charged_to_reductions() {
        use dreamvm_ir::ExtFunc;

        let atom_table = make_atom_table();
        let mut bif_table = BifTable::new();
        const HEAVY_COST: u32 = 137;
        bif_table.extend(std::iter::once((
            "costtest",
            "heavy",
            0u32,
            HEAVY_COST,
            bif_returns_ok as dreamvm_bif_erlang::BifFn,
        )));

        let mod_idx = atom_table.intern("k3mod").unwrap();
        let fun_idx = atom_table.intern("go").unwrap();
        let callee_mod = atom_table.intern("costtest").unwrap();
        let callee_fun = atom_table.intern("heavy").unwrap();

        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt {
                arity: 0,
                dest: ExtFunc {
                    module: callee_mod,
                    function: callee_fun,
                    arity: 0,
                },
            },
            Instruction::Return,
        ];
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0);
        let module = DreamModule::with_defaults(
            mod_idx,
            vec![dreamvm_ir::FunctionIr {
                name: fun_idx.clone(),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );

        let mut process = Process::new(test_pid());
        process.ip = 0;
        let budget = process.fcalls;
        // preemptible = false: we want to observe the charge without the
        // reduction-boundary yield interfering.
        let result = dispatch_loop::<LatencyPolicy>(&mut process, &module, &bif_table, None, false)
            .expect("heavy BIF call must succeed");
        assert_eq!(
            result,
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
        );

        // Reductions consumed: the Label (cost 1), the CallExt opcode (cost 1),
        // the BIF's declared cost, and the Return (cost 1). The exact opcode
        // costs are uniform 1 under LatencyPolicy; assert the BIF cost dominates
        // and the total charge is at least the BIF cost.
        let consumed = budget - process.fcalls;
        assert!(
            consumed >= HEAVY_COST as i32,
            "the BIF's declared cost ({HEAVY_COST}) must be charged: consumed {consumed}"
        );
        assert!(
            consumed <= HEAVY_COST as i32 + 8,
            "consumed ({consumed}) should be the BIF cost plus a few uniform-cost \
             opcodes, not wildly more"
        );
    }

    /// K3 (B5): the ETS scan family is classified for size-proportional charging.
    #[test]
    fn ets_scan_family_classification() {
        for f in [
            "select",
            "select_count",
            "select_delete",
            "select_replace",
            "match",
            "match_object",
            "match_delete",
        ] {
            assert!(is_ets_scan_family(f), "{f} is a scan-family op");
        }
        for f in ["new", "insert", "lookup", "delete", "first", "info"] {
            assert!(!is_ets_scan_family(f), "{f} is NOT a scan-family op");
        }
    }

    // -----------------------------------------------------------------------
    // H1b: bs_set_position bounds guard
    //
    // `bs_set_position` must reject any saved-position value that exceeds the
    // total bit length of the match context.  Without the guard, an
    // out-of-bounds position silently corrupts `bits_remaining()` (usize
    // subtraction underflow in release builds; panic in debug builds).
    //
    // The test drives the real dispatch loop: a 4-byte binary (32 bits) is
    // converted to a match context in X[0]; X[1] holds the out-of-bounds
    // position 64.  `BsSetPosition` must produce `InterpError::UnsupportedInstruction`.
    //
    // Negative-position case: a position of -1 encodes as `i64` and must
    // also be rejected before the cast to `usize`.
    // -----------------------------------------------------------------------

    /// Construct a minimal module that runs `BsStartMatch3 -> BsGetPosition ->
    /// Move(pos_override) -> BsSetPosition -> Return`.
    ///
    /// X[0] = input binary; after start_match X[0] holds the context,
    /// X[1] holds the saved position 0 from get_position, then Move overwrites
    /// X[1] with the caller-supplied `bad_pos`, and BsSetPosition tries to
    /// apply it.
    fn bs_set_position_oob_module(bad_pos: i64) -> DreamModule {
        use dreamvm_ir::Label;
        // Label 1 -> fail branch for start_match (should not trigger since
        // input is always a binary in this test).
        let fail = Label(1);
        let instructions = vec![
            Instruction::Label { n: 2 },
            // bs_start_match3 X[0] -> X[0]; fail -> L1.
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            // bs_get_position X[0], X[1], live=1 -- save bit pos 0 into X[1].
            Instruction::BsGetPosition {
                ctx: Operand::Register(Register::X(0)),
                dst: Register::X(1),
                live: 1,
            },
            // Overwrite X[1] with the bad position literal.
            Instruction::Move {
                src: Operand::Literal(Term::from(bad_pos)),
                dst: Register::X(1),
            },
            // bs_set_position: try to set the context to `bad_pos`.
            Instruction::BsSetPosition {
                ctx: Operand::Register(Register::X(0)),
                pos: Operand::Register(Register::X(1)),
            },
            Instruction::Return,
            // Fail label (bs_start_match3 branches here on non-binary).
            Instruction::Label { n: 1 },
            Instruction::Return,
        ];
        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_set_pos_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 6usize); // index of Label{n:1}
        label_offsets.insert(Label(2), 0usize); // index of Label{n:2}
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_set_position_oob_returns_error_not_panic() {
        // A 4-byte binary has 32 bits.  Position 64 is beyond the end.
        // Before the fix: debug build panics (usize underflow in bits_remaining);
        // release build silently corrupts bits_remaining().
        // After the fix: returns InterpError::UnsupportedInstruction.
        let module = bs_set_position_oob_module(64);
        let bif_table = BifTable::new();
        let mut process = make_process();
        let bin = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.x_regs[0] = bin;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(
            matches!(result, Err(InterpError::UnsupportedInstruction { .. })),
            "bs_set_position with out-of-bounds pos must return UnsupportedInstruction; got {result:?}"
        );
    }

    #[test]
    fn bs_set_position_negative_pos_returns_error() {
        // A negative saved position is never valid (bit positions are unsigned).
        // Before the fix: the `new_pos as usize` cast wraps to a huge value,
        // causing a subsequent bits_remaining() underflow or subtraction panic.
        // After the fix: the negative check fires before the cast.
        let module = bs_set_position_oob_module(-1);
        let bif_table = BifTable::new();
        let mut process = make_process();
        let bin = Term::binary(vec![0x00, 0x01]);
        process.x_regs[0] = bin;
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(
            matches!(result, Err(InterpError::UnsupportedInstruction { .. })),
            "bs_set_position with negative pos must return UnsupportedInstruction; got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // bs_init_writable -- X(0) must come back as an empty binary regardless
    // of what the size hint was. DREAM's binary representation is immutable;
    // the writable-binary optimisation collapses into copy-on-append so the
    // size hint is intentionally ignored.
    // -----------------------------------------------------------------------

    fn bs_init_writable_module() -> DreamModule {
        use dreamvm_ir::Label;
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::BsInitWritable,
            Instruction::Return,
        ];
        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_init_writable_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_init_writable_replaces_x0_with_empty_binary() {
        let module = bs_init_writable_module();
        let bif_table = BifTable::new();
        let mut process = make_process();
        // X(0) carries an arbitrary size hint -- the implementation must
        // overwrite it with an empty binary regardless of the value.
        process.x_regs[0] = Term::from(1024i64);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_init_writable run failed: {result:?}");
        assert_eq!(
            process.x_regs[0],
            Term::binary(Vec::new()),
            "X(0) must be an empty binary after bs_init_writable"
        );
    }

    #[test]
    fn bs_init_writable_accepts_negative_or_non_int_size_hint() {
        // C BEAM falls back to a 1024-byte default when the size is non-small
        // or negative (`erl_bits.c:2007`); the visible result is still an
        // empty binary. Pin that DREAM matches the visible outcome rather
        // than crashing on non-integer / negative inputs.
        let module = bs_init_writable_module();
        let bif_table = BifTable::new();

        for hint in [
            Term::from(-1i64),
            Term::from(0i64),
            Term::binary(b"not-an-int".to_vec()),
        ] {
            let mut process = make_process();
            process.x_regs[0] = hint.clone();
            process.ip = 0;
            let result = run(&mut process, &module, &bif_table, None);
            assert!(
                result.is_ok(),
                "bs_init_writable must accept size hint {hint:?}; got {result:?}"
            );
            assert_eq!(
                process.x_regs[0],
                Term::binary(Vec::new()),
                "X(0) must be empty binary after bs_init_writable (hint {hint:?})"
            );
        }
    }

    // -----------------------------------------------------------------------
    // bs_skip_bits2 -- legacy skip-bits opcode. Advances the match context
    // by Sz*Unit bits; shortfalls branch to fail without mutating the
    // context register.
    // -----------------------------------------------------------------------

    fn bs_skip_bits2_module(size: Operand, unit: u32) -> DreamModule {
        use dreamvm_ir::Label;

        let fail = Label(1);
        let return_label = Label(2);
        let instructions = vec![
            Instruction::Label { n: 3 },
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            Instruction::BsSkipBits2 {
                fail,
                ms: Operand::Register(Register::X(0)),
                size,
                unit,
            },
            // Save the new position into X[1] so the test can assert on it.
            Instruction::BsGetPosition {
                ctx: Operand::Register(Register::X(0)),
                dst: Register::X(1),
                live: 2,
            },
            Instruction::Jump {
                label: return_label,
            },
            // Fail branch sentinel.
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(1),
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];

        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_skip_bits2_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(3), 0usize);
        label_offsets.insert(Label(1), 5usize);
        label_offsets.insert(Label(2), 7usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_skip_bits2_advances_position() {
        // Skip 2*8 = 16 bits of a 4-byte input; the position should be 16.
        let module = bs_skip_bits2_module(Operand::Literal(Term::from(2i64)), 8);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_skip_bits2 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(16i64));
    }

    #[test]
    fn bs_skip_bits2_shortfall_branches_to_fail() {
        // Skip 5*8 = 40 bits of a 4-byte (32-bit) input -- shortfall.
        let module = bs_skip_bits2_module(Operand::Literal(Term::from(5i64)), 8);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_skip_bits2 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64), "expected fail branch");
    }

    #[test]
    fn bs_skip_bits2_negative_size_branches_to_fail() {
        let module = bs_skip_bits2_module(Operand::Literal(Term::from(-1i64)), 8);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_skip_bits2 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64), "expected fail branch");
    }

    // -----------------------------------------------------------------------
    // bs_get_binary2 -- legacy fixed-size / all-remaining binary extract.
    //
    // The opcode reads the match context from `ms`, optionally branches to
    // `fail` on a shortfall, and lands the extracted sub-binary in `dst`.
    // We pin both shapes: a fixed-size read that succeeds (advances the
    // context, populates dst) and a shortfall that branches without
    // mutating the source register.
    // -----------------------------------------------------------------------

    fn bs_get_binary2_module(size: Operand, size_all: bool) -> DreamModule {
        use dreamvm_ir::{BsFieldFlags, Label};

        let fail = Label(1);
        let return_label = Label(2);
        let instructions = vec![
            Instruction::Label { n: 3 },
            // bs_start_match3 X[0] -> X[0]; non-binary src branches to fail.
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            // bs_get_binary2 X[0] -> X[1]; shortfall branches to fail.
            Instruction::BsGetBinary2 {
                fail,
                ms: Operand::Register(Register::X(0)),
                live: 2,
                size,
                size_all,
                unit: 8,
                flags: BsFieldFlags::default(),
                dst: Register::X(1),
            },
            // Success path: leave X[0]=ctx, X[1]=extracted, return.
            Instruction::Jump {
                label: return_label,
            },
            // Fail label -- mark by writing the atom 'fail_branch' into X[1]
            // so the test can distinguish success from branch.
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(1),
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];

        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_get_binary2_test").unwrap();
        let mut label_offsets = HashMap::new();
        // Index of each Label{n} in `instructions`.
        label_offsets.insert(Label(3), 0usize);
        label_offsets.insert(Label(1), 4usize);
        label_offsets.insert(Label(2), 6usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_get_binary2_fixed_size_extracts_prefix() {
        // 4-byte input; extract 2 bytes (size=2, unit=8 = 16 bits).
        // Expect X[1] to hold the first 2 bytes as a binary.
        let module = bs_get_binary2_module(Operand::Literal(Term::from(2i64)), false);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_binary2 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::binary(vec![0xAA, 0xBB]),
            "extracted prefix mismatch"
        );
    }

    #[test]
    fn bs_get_binary2_shortfall_branches_to_fail() {
        // 4-byte input; ask for 5 bytes (40 bits). Must branch to fail.
        let module = bs_get_binary2_module(Operand::Literal(Term::from(5i64)), false);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_binary2 run failed: {result:?}");
        // Fail-branch sentinel: Move -1 into X[1].
        assert_eq!(
            process.x_regs[1],
            Term::from(-1i64),
            "expected fail branch sentinel; got {:?}",
            process.x_regs[1]
        );
    }

    #[test]
    fn bs_get_binary2_size_all_takes_remainder() {
        // size_all extracts the whole remaining tail. With a fresh context
        // that's the whole 4-byte input.
        let module = bs_get_binary2_module(Operand::Literal(Term::from(0i64)), true);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x01, 0x02, 0x03, 0x04]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_binary2 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::binary(vec![0x01, 0x02, 0x03, 0x04]),
            "all-remaining tail mismatch"
        );
    }

    #[test]
    fn bs_get_binary2_negative_size_branches_to_fail() {
        // A negative size is invalid in BEAM; the match fails (no badarg
        // raised) -- mirrors the C-side behaviour of erts_bs_get_binary_2.
        let module = bs_get_binary2_module(Operand::Literal(Term::from(-1i64)), false);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_binary2 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::from(-1i64),
            "expected fail branch sentinel"
        );
    }

    // -----------------------------------------------------------------------
    // bs_get_utf8 -- one UTF-8 code point per call; bad sequences and
    // truncated buffers branch to fail without committing.
    // -----------------------------------------------------------------------

    fn bs_get_utf8_module() -> DreamModule {
        use dreamvm_ir::Label;

        let fail = Label(1);
        let return_label = Label(2);
        let instructions = vec![
            Instruction::Label { n: 3 },
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            Instruction::BsGetUtf8 {
                fail,
                ms: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Jump {
                label: return_label,
            },
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(1),
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_get_utf8_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(3), 0usize);
        label_offsets.insert(Label(1), 4usize);
        label_offsets.insert(Label(2), 6usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_get_utf8_decodes_ascii_codepoint() {
        let module = bs_get_utf8_module();
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(b"A".to_vec());
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf8 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::from(0x41i64),
            "expected 'A' = U+0041"
        );
    }

    #[test]
    fn bs_get_utf8_decodes_multibyte_codepoint() {
        // U+1F600 = 0xF0 0x9F 0x98 0x80
        let module = bs_get_utf8_module();
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xF0, 0x9F, 0x98, 0x80]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf8 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x1F600i64));
    }

    #[test]
    fn bs_get_utf8_truncated_branches_to_fail() {
        // Lead announces 2-byte sequence; only 1 byte available.
        let module = bs_get_utf8_module();
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xC3]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf8 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::from(-1i64),
            "expected fail branch sentinel"
        );
    }

    #[test]
    fn bs_get_utf8_malformed_branches_to_fail() {
        // Lone continuation byte 0x80 -- not a valid first byte.
        let module = bs_get_utf8_module();
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x80]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf8 run failed: {result:?}");
        assert_eq!(
            process.x_regs[1],
            Term::from(-1i64),
            "expected fail branch sentinel"
        );
    }

    // -----------------------------------------------------------------------
    // bs_get_utf16 -- one UTF-16 code point per call; surrogate pairs join,
    // malformed lead and truncated buffers branch to fail. Endianness is
    // selected by the BsFieldFlags `little` bit.
    // -----------------------------------------------------------------------

    fn bs_get_utf16_module(flags: dreamvm_ir::BsFieldFlags) -> DreamModule {
        use dreamvm_ir::Label;

        let fail = Label(1);
        let return_label = Label(2);
        let instructions = vec![
            Instruction::Label { n: 3 },
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            Instruction::BsGetUtf16 {
                fail,
                ms: Operand::Register(Register::X(0)),
                flags,
                dst: Register::X(1),
            },
            Instruction::Jump {
                label: return_label,
            },
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(1),
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_get_utf16_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(3), 0usize);
        label_offsets.insert(Label(1), 4usize);
        label_offsets.insert(Label(2), 6usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_get_utf16_decodes_bmp_big_endian() {
        // U+00E4 = 0x00 0xE4 (BE).
        let module = bs_get_utf16_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x00, 0xE4]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf16 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x00E4i64));
    }

    #[test]
    fn bs_get_utf16_decodes_surrogate_pair_big_endian() {
        // U+1F600 = surrogate pair D83D / DE00 in BE bytes.
        let module = bs_get_utf16_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xD8, 0x3D, 0xDE, 0x00]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf16 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x1F600i64));
    }

    #[test]
    fn bs_get_utf16_decodes_bmp_little_endian() {
        // U+00E4 little-endian = 0xE4 0x00.
        let flags = dreamvm_ir::BsFieldFlags {
            little: true,
            ..Default::default()
        };
        let module = bs_get_utf16_module(flags);
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xE4, 0x00]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf16 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x00E4i64));
    }

    #[test]
    fn bs_get_utf16_truncated_branches_to_fail() {
        // One byte is not enough for a 16-bit code unit.
        let module = bs_get_utf16_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xD8]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf16 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64));
    }

    #[test]
    fn bs_get_utf16_lone_low_surrogate_branches_to_fail() {
        // 0xDC00 alone is a low surrogate -- invalid lead.
        let module = bs_get_utf16_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0xDC, 0x00]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf16 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64));
    }

    // -----------------------------------------------------------------------
    // bs_get_utf32 -- single 32-bit codepoint read + validate fold. The
    // shape mirrors bs_get_utf16 (with Flags); commit-on-success means a
    // non-codepoint value leaves the context unchanged.
    // -----------------------------------------------------------------------

    fn bs_get_utf32_module(flags: dreamvm_ir::BsFieldFlags) -> DreamModule {
        use dreamvm_ir::Label;

        let fail = Label(1);
        let return_label = Label(2);
        let instructions = vec![
            Instruction::Label { n: 3 },
            Instruction::BsStartMatch3 {
                fail,
                src: Operand::Register(Register::X(0)),
                live: 1,
                dst: Register::X(0),
            },
            Instruction::BsGetUtf32 {
                fail,
                ms: Operand::Register(Register::X(0)),
                flags,
                dst: Register::X(1),
            },
            Instruction::Jump {
                label: return_label,
            },
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(1),
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        let atom_table = make_atom_table();
        let name = atom_table.intern("bs_get_utf32_test").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(3), 0usize);
        label_offsets.insert(Label(1), 4usize);
        label_offsets.insert(Label(2), 6usize);
        DreamModule::with_defaults(name, Vec::new(), instructions, label_offsets)
    }

    #[test]
    fn bs_get_utf32_decodes_bmp_big_endian() {
        let module = bs_get_utf32_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x00, 0x00, 0x00, 0x41]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf32 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x0041i64));
    }

    #[test]
    fn bs_get_utf32_decodes_supplementary_little_endian() {
        let flags = dreamvm_ir::BsFieldFlags {
            little: true,
            ..Default::default()
        };
        let module = bs_get_utf32_module(flags);
        let bif_table = BifTable::new();
        let mut process = make_process();
        // U+1F600 LE = 00 F6 01 00.
        process.x_regs[0] = Term::binary(vec![0x00, 0xF6, 0x01, 0x00]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf32 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(0x1F600i64));
    }

    #[test]
    fn bs_get_utf32_above_max_branches_to_fail() {
        let module = bs_get_utf32_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x00, 0x11, 0x00, 0x00]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf32 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64));
    }

    #[test]
    fn bs_get_utf32_truncated_branches_to_fail() {
        let module = bs_get_utf32_module(dreamvm_ir::BsFieldFlags::default());
        let bif_table = BifTable::new();
        let mut process = make_process();
        process.x_regs[0] = Term::binary(vec![0x00, 0x00, 0x41]);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, None);
        assert!(result.is_ok(), "bs_get_utf32 run failed: {result:?}");
        assert_eq!(process.x_regs[1], Term::from(-1i64));
    }

    #[test]
    fn bs_set_position_exact_end_is_valid() {
        // Position equal to bit_len (the one-past-the-end sentinel) is valid:
        // it means "at the end, bits_remaining() == 0".  OTP permits this
        // (bs_get_position on an exhausted context returns bit_len, and
        // bs_set_position with that value must restore the exhausted state).
        let module = bs_set_position_oob_module(32); // exactly 32 bits = end of 4-byte binary
        let bif_table = BifTable::new();
        let mut process = make_process();
        let bin = Term::binary(vec![0xAA, 0xBB, 0xCC, 0xDD]);
        process.x_regs[0] = bin;
        process.ip = 0;
        // Should succeed (return the value in X[0], which is the context term).
        let result = run(&mut process, &module, &bif_table, None);
        assert!(
            result.is_ok(),
            "bs_set_position at exact bit_len must succeed; got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Chain T: large-map HAMT representation + iteration order fixtures.
    // Real .beam fixtures compiled against OTP 29.0.1.
    // -----------------------------------------------------------------------

    /// Chain T: 100-entry map iteration via maps:to_list/1 returns ascending keys.
    ///
    /// Exercises `Repr::HamtMap` iteration path: the map has 100 entries,
    /// which exceeds `MAP_SMALL_MAP_LIMIT` (32) and forces the HAMT
    /// representation. `map_large_iteration:run/0` returns `ok` iff every
    /// consecutive key in `maps:to_list/1` output is strictly ascending.
    ///
    /// OTP source: `erts/emulator/beam/erl_map.h` `MAP_SMALL_MAP_LIMIT` = 32;
    /// `lib/stdlib/src/maps.erl` `to_list/1`.
    ///
    #[test]
    fn map_large_iteration_sorted_order() {
        let result = run_fixture("map_large_iteration", "run", &[]);
        match result {
            Ok(t) => assert!(
                matches!(t.0, dreamvm_term::Repr::Atom(ref a) if a.atom().as_str() == "ok"),
                "map_large_iteration:run/0 must return ok; got {t:?}"
            ),
            Err(e) => panic!("map_large_iteration:run/0 raised exception: {e:?}"),
        }
    }

    /// Chain T: maps with same logical content compare equal across construction paths.
    ///
    /// Exercises `Repr::Map` and `Repr::HamtMap` equality: maps built from
    /// forward and reverse pair lists must be `=:=`. Also checks cross-size
    /// non-equality and value-mismatch non-equality.
    ///
    /// OTP source: map equality semantics per `erts/emulator/beam/utils.c`
    /// `compare_terms` flatmap / hashmap arms.
    ///
    #[test]
    fn map_compare_equality_across_representations() {
        let result = run_fixture("map_compare", "run", &[]);
        match result {
            Ok(t) => assert!(
                matches!(t.0, dreamvm_term::Repr::Atom(ref a) if a.atom().as_str() == "ok"),
                "map_compare:run/0 must return ok; got {t:?}"
            ),
            Err(e) => panic!("map_compare:run/0 raised exception: {e:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Task #43: trace-flag PCB fast-path
    //
    // Verify that Process initialises trace_flags to 0 so the no-trace
    // fast-path guard (`process.trace_flags != 0`) is inactive on a fresh
    // process.  Also verify that writing the field works correctly -- the
    // scheduler syncs it from Process.flags.trace_flags at slot entry; these
    // tests exercise the field in isolation.
    //
    // OTP design rationale: trace flags live directly on the PCB so the
    // no-trace check at every call site is a single field load with no table
    // indirection.  DREAM mirrors this via a slot-entry sync from the
    // authoritative Process.flags.
    // -----------------------------------------------------------------------

    /// A freshly-created `Process` has trace_flags == 0.
    ///
    /// This is the invariant the fast-path guard relies on: a new process is
    /// never traced until `erts_internal:trace` explicitly sets the flag on
    /// its `Process.flags.trace_flags` and the next slot sync propagates it.
    #[test]
    fn process_impl_trace_flags_initialised_to_zero() {
        let proc = Process::new(test_pid());
        assert_eq!(
            proc.trace_flags, 0,
            "Process::new must initialise trace_flags to 0; \
             otherwise the no-trace fast-path guard misfires"
        );
    }

    /// trace_flags can be updated (simulating the slot-entry scheduler sync).
    ///
    /// The scheduler writes `task.interp.trace_flags = Process.flags.trace_flags`
    /// at each slot entry.  This test exercises the write path so any accidental
    /// typing change (e.g. the field becoming private) produces a compile error
    /// rather than a silent behavioural break.
    #[test]
    fn process_impl_trace_flags_writable() {
        use dreamvm_process::trace_flags::TRACE_CALLS;

        let mut proc = Process::new(test_pid());
        assert_eq!(proc.trace_flags, 0, "starts at zero");

        // Simulate slot-entry sync: the scheduler reads Process.flags.trace_flags
        // and copies it here.
        proc.trace_flags = TRACE_CALLS;
        assert_ne!(proc.trace_flags, 0, "after sync, fast-path guard fires");

        // Clearing mirrors the transition back to no-trace.
        proc.trace_flags = 0;
        assert_eq!(
            proc.trace_flags, 0,
            "after clear, fast-path guard is inactive"
        );
    }

    // -----------------------------------------------------------------------
    // #sr-1 -- Selective receive reduction charge
    //
    // OTP reference: `erts/emulator/beam/emu/msg_instrs.tab::loop_rec_end` --
    //   `FCALLS--` before jumping back to `loop_rec__`. Each non-matching
    //   message scan charges exactly 1 reduction.
    //
    // DREAM mirrors this via `charge_reductions(1)` in `op_loop_rec_end` (the
    // cost model sets both `LoopRec` and `LoopRecEnd` to 0 so the only charge
    // is this explicit one, matching OTP's 1-per-scan count).
    //
    // Test layout (selective receive module matching only the atom `go`):
    //
    //   ip=0  Label(1)                               -- loop top
    //   ip=1  LoopRec { fail: Label(3), dst: X(0) }  -- peek msg; goto L3 if empty
    //   ip=2  IsEqExact { fail: Label(2), a: X(0), b: go }  -- match guard
    //   ip=3  RemoveMessage                           -- consume matched message
    //   ip=4  Return                                  -- return X(0) (== go)
    //   ip=5  Label(2)                                -- loop_rec_end target
    //   ip=6  LoopRecEnd { start: Label(1) }          -- advance + charge 1 red.
    //   ip=7  Label(3)                                -- wait label
    //   ip=8  Wait { start: Label(1) }                -- park
    // -----------------------------------------------------------------------

    /// Build a selective-receive module that accepts only the atom `go`.
    ///
    /// The module is used to assert that scanning a non-matching message charges
    /// exactly 1 reduction (via `op_loop_rec_end`) and that the process yields
    /// when the budget is exhausted.
    fn selective_receive_go_module(atom_table: &AtomTable) -> DreamModule {
        use dreamvm_ir::FunctionIr;
        let name = atom_table.intern("sr_test").unwrap();
        let go = atom_table.intern("go").unwrap();
        let mut label_offsets = HashMap::new();
        label_offsets.insert(Label(1), 0usize); // loop top
        label_offsets.insert(Label(2), 5usize); // loop_rec_end target
        label_offsets.insert(Label(3), 7usize); // wait label
        DreamModule::with_defaults(
            name,
            vec![FunctionIr {
                name: atom_table.intern("run").unwrap(),
                arity: 0,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 }, // ip 0 -- loop top
                Instruction::LoopRec {
                    // ip 1
                    fail: Label(3),
                    dst: Register::X(0),
                },
                Instruction::IsEqExact {
                    // ip 2 -- guard: x0 == go?
                    fail: Label(2),
                    a: Operand::Register(Register::X(0)),
                    b: Operand::Literal(Term(Repr::Atom(go))),
                },
                Instruction::RemoveMessage,  // ip 3
                Instruction::Return,         // ip 4 -- returns X(0) = go
                Instruction::Label { n: 2 }, // ip 5 -- loop_rec_end target
                Instruction::LoopRecEnd {
                    // ip 6 -- advance mailbox save pointer; charge 1 reduction
                    start: Label(1),
                },
                Instruction::Label { n: 3 }, // ip 7 -- wait label
                Instruction::Wait { start: Label(1) }, // ip 8
            ],
            label_offsets,
        )
    }

    /// Selective receive against a large mailbox yields at the reduction boundary.
    ///
    /// Pre-condition: SLOT_BUDGET = 4000 reductions.
    ///
    /// Pre-populate the mailbox with 5000 non-matching integers followed by the
    /// atom `go`. Without the per-scan reduction charge, the process would scan
    /// all 5001 messages in a single slot. With the charge (1 reduction per
    /// `loop_rec_end`), fcalls hits <= 0 before `go` is reached and the dispatch
    /// loop returns `Yielded`.
    ///
    /// After the yield the process is resumed (with a fresh fcalls budget) and
    /// must eventually return `go`.
    #[test]
    fn selective_receive_large_mailbox_yields_at_budget() {
        use dreamvm_bif_erlang::ProcessBifTable;
        use dreamvm_process::{ProcessTable, SpawnOpts};
        use std::sync::Arc;

        const NON_MATCHING: usize = 5000;
        const SLOT_BUDGET: i32 = LatencyPolicy::SLOT_BUDGET;

        let atom_table = Arc::new(make_atom_table());
        let module = selective_receive_go_module(&atom_table);
        let bif_table = BifTable::new();
        let process_bif_table = ProcessBifTable::new();

        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());

        // Pre-populate the mailbox with NON_MATCHING non-matching integers
        // followed by the atom `go`.
        if let Some(proc) = process_table.get_mut(&caller_erl_pid) {
            for i in 0..NON_MATCHING {
                proc.push_with_token(Term::from(i as i64), None);
            }
            let go = atom_table.intern("go").unwrap();
            proc.push_with_token(Term(Repr::Atom(go)), None);
        }

        let mut process = Process::new(dreamvm_term::Pid::new(caller_erl_pid.clone()));
        process.ip = 0;

        // First slot: must yield (NON_MATCHING=5000 > SLOT_BUDGET=4000).
        // Use `Dispatcher::new(...).run()` (preemptible=true by default) rather
        // than `dispatch_loop(..., false)` -- the scheduler uses the same path.
        {
            let mut ctx =
                ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
            let result = Dispatcher::new(&mut process, &module, &bif_table, Some(&mut ctx)).run();
            match result {
                Err(InterpError::Yielded { resume_ip }) => {
                    assert!(
                        process.fcalls <= 0,
                        "Yielded with fcalls={}: must have exhausted the budget \
                         scanning non-matching messages",
                        process.fcalls
                    );
                    assert!(
                        resume_ip < module.instructions.len(),
                        "resume_ip={resume_ip} must be a valid instruction offset"
                    );
                }
                Ok(term) => panic!(
                    "Expected Yielded on first slot (NON_MATCHING={NON_MATCHING} > \
                     SLOT_BUDGET={SLOT_BUDGET}), but got Ok({term:?}). \
                     The per-scan reduction charge is likely not firing."
                ),
                Err(other) => panic!(
                    "Expected Yielded on first slot, got {other:?}. \
                     NON_MATCHING={NON_MATCHING}, SLOT_BUDGET={SLOT_BUDGET}."
                ),
            }
        }

        // Resume slots: drive to completion. Give it enough slots to finish.
        // With NON_MATCHING=5000 and SLOT_BUDGET=4000, we need at most 2 slots
        // to scan all non-matching messages plus 1 slot to return `go`.
        let go_atom_str = "go";
        for slot in 0..10 {
            process.fcalls = SLOT_BUDGET; // reset budget for each new slot
            let mut ctx =
                ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
            match Dispatcher::new(&mut process, &module, &bif_table, Some(&mut ctx)).run() {
                Ok(term) => match &term.0 {
                    Repr::Atom(a) if a.atom().as_str() == go_atom_str => return,
                    other => panic!(
                        "selective receive returned wrong value: {other:?}; \
                         expected atom `go`"
                    ),
                },
                Err(InterpError::Yielded { .. }) => continue, // keep going
                Err(InterpError::WaitingForMessage { .. }) => {
                    panic!("parked on Wait -- `go` was not in the mailbox when expected")
                }
                Err(other) => panic!("unexpected error on resume slot {slot}: {other:?}"),
            }
        }
        panic!(
            "selective receive did not return `go` within 10 resume slots; \
             the scheduler is not resuming through the non-matching messages correctly"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:ets_raw_first/1 + ets_raw_next/2 (task #122)
    //
    // These BIFs are dispatched through `dispatch_erts_internal_bif` and need
    // `EtsRegistry` access via `ProcessBifCtx`.  The tests below set up a
    // minimal `ProcessBifCtx` with a real `EtsRegistry` and call
    // `dispatch::runtime_erts_internal::dispatch_erts_internal_bif` directly,
    // bypassing the interpreter loop.
    // -----------------------------------------------------------------------

    /// Helper: build a minimal ProcessBifCtx with a real EtsRegistry.
    fn make_ets_ctx<'a>(
        table: &'a mut ProcessTable,
        bif_table: &'a ProcessBifTable,
        atom_table: &'a AtomTable,
        ets_bif_table: &'a EtsBifTable,
        ets_registry: &'a mut EtsRegistry,
    ) -> ProcessBifCtx<'a> {
        let mut ctx = ProcessBifCtx::for_test(table, bif_table, atom_table);
        ctx.ets_bif_table = Some(ets_bif_table);
        ctx.ets_registry = Some(ets_registry);
        ctx
    }

    /// Helper: make a test ERL PID without requiring a ProcessTable.
    fn test_owner_pid() -> erly_symbols::Pid {
        erly_symbols::Pid::new(
            "nonode@nohost".parse::<erly_symbols::Atom>().unwrap(),
            99,
            0,
            0,
        )
    }

    /// `erts_internal:ets_raw_first/1` on an empty table returns `'$end_of_table'`.
    #[test]
    fn ets_raw_first_empty_table_returns_end_of_table() {
        let atom_table = std::sync::Arc::new(make_atom_table());
        let process_bif_table = ProcessBifTable::new();
        let mut process_table = ProcessTable::new(atom_table.clone());
        let ets_bif_table = EtsBifTable::new();
        let mut reg = EtsRegistry::new();
        let owner_erl = test_owner_pid();

        // Create an empty set table (anonymous: name is just an atom used as Tid term).
        let tab_name = Term::atom(erly_symbols::Atom::from_utf8(b"raw_test").unwrap());
        let table_opts = TableOptions {
            table_type: TableType::Set,
            ..TableOptions::default()
        };
        let tid = reg
            .new_table(tab_name, table_opts, owner_erl.clone())
            .unwrap();
        let tid_term = tid.to_term();

        let mut ctx = make_ets_ctx(
            &mut process_table,
            &process_bif_table,
            &atom_table,
            &ets_bif_table,
            &mut reg,
        );
        let result = dispatch::runtime_erts_internal::dispatch_erts_internal_bif(
            "ets_raw_first",
            1,
            &[tid_term],
            &mut ctx,
            &owner_erl,
        );
        let end_of_table = Term::atom(erly_symbols::Atom::from_utf8(b"$end_of_table").unwrap());
        assert_eq!(
            result,
            Some(Ok(end_of_table)),
            "ets_raw_first on empty table must return '$end_of_table'"
        );
    }

    /// `erts_internal:ets_raw_first/1` on a populated table returns the first key.
    ///
    /// Inserts three entries and checks that `ets_raw_first` returns a term that
    /// is a key in the table (exact order depends on table type).
    #[test]
    fn ets_raw_first_populated_table_returns_a_key() {
        let atom_table = std::sync::Arc::new(make_atom_table());
        let process_bif_table = ProcessBifTable::new();
        let mut process_table = ProcessTable::new(atom_table.clone());
        let ets_bif_table = EtsBifTable::new();
        let mut reg = EtsRegistry::new();
        let owner_erl = test_owner_pid();

        let tab_name = Term::atom(erly_symbols::Atom::from_utf8(b"raw_test_pop").unwrap());
        let table_opts = TableOptions {
            table_type: TableType::Set,
            ..TableOptions::default()
        };
        let tid = reg
            .new_table(tab_name, table_opts, owner_erl.clone())
            .unwrap();
        let tid_term = tid.to_term();

        // Insert three key-value pairs.  Key is always element 1 of the tuple.
        for k in 1..=3i64 {
            let obj = Term(Repr::Tuple(vec![
                Term(Repr::Int(k)),
                Term(Repr::Int(k * 10)),
            ]));
            reg.insert(&tid_term, &owner_erl, obj).unwrap();
        }

        let mut ctx = make_ets_ctx(
            &mut process_table,
            &process_bif_table,
            &atom_table,
            &ets_bif_table,
            &mut reg,
        );
        let result = dispatch::runtime_erts_internal::dispatch_erts_internal_bif(
            "ets_raw_first",
            1,
            &[tid_term],
            &mut ctx,
            &owner_erl,
        );
        let end_of_table = Term::atom(erly_symbols::Atom::from_utf8(b"$end_of_table").unwrap());
        let key = result.unwrap().unwrap();
        assert_ne!(
            key, end_of_table,
            "ets_raw_first on non-empty table must return a key"
        );
        // Key must be one of 1..=3.
        assert!(
            matches!(&key.0, Repr::Int(n) if (1..=3).contains(n)),
            "key must be in 1..=3, got {key:?}"
        );
    }

    /// `erts_internal:ets_raw_next/2` returns `'$end_of_table'` after the last key.
    #[test]
    fn ets_raw_next_after_last_key_returns_end_of_table() {
        let atom_table = std::sync::Arc::new(make_atom_table());
        let process_bif_table = ProcessBifTable::new();
        let mut process_table = ProcessTable::new(atom_table.clone());
        let ets_bif_table = EtsBifTable::new();
        let mut reg = EtsRegistry::new();
        let owner_erl = test_owner_pid();

        let tab_name = Term::atom(erly_symbols::Atom::from_utf8(b"raw_next_test").unwrap());
        let table_opts = TableOptions {
            table_type: TableType::Set,
            ..TableOptions::default()
        };
        let tid = reg
            .new_table(tab_name, table_opts, owner_erl.clone())
            .unwrap();
        let tid_term = tid.to_term();

        // Insert one entry with key 42.
        let obj = Term(Repr::Tuple(vec![Term(Repr::Int(42)), Term(Repr::Int(0))]));
        reg.insert(&tid_term, &owner_erl, obj).unwrap();

        // first -> 42
        let first_key = {
            let mut ctx = make_ets_ctx(
                &mut process_table,
                &process_bif_table,
                &atom_table,
                &ets_bif_table,
                &mut reg,
            );
            dispatch::runtime_erts_internal::dispatch_erts_internal_bif(
                "ets_raw_first",
                1,
                std::slice::from_ref(&tid_term),
                &mut ctx,
                &owner_erl,
            )
            .unwrap()
            .unwrap()
        };
        assert_eq!(first_key, Term(Repr::Int(42)));

        // next(42) -> '$end_of_table'
        let mut ctx2 = make_ets_ctx(
            &mut process_table,
            &process_bif_table,
            &atom_table,
            &ets_bif_table,
            &mut reg,
        );
        let next_result = dispatch::runtime_erts_internal::dispatch_erts_internal_bif(
            "ets_raw_next",
            2,
            &[tid_term, first_key],
            &mut ctx2,
            &owner_erl,
        );
        let end_of_table = Term::atom(erly_symbols::Atom::from_utf8(b"$end_of_table").unwrap());
        assert_eq!(
            next_result,
            Some(Ok(end_of_table)),
            "ets_raw_next after last key must return '$end_of_table'"
        );
    }

    // -----------------------------------------------------------------------
    // code_module_status / all_loaded / module_status -- BL-STDLIB-10
    //
    // Tests for the `code:all_loaded/0`, `code:module_status/0`, and
    // `code:module_status/1` BIFs landed in BL-STDLIB-10.
    //
    // Strategy: test the `code_module_status` helper directly (no dispatch
    // machinery needed -- it is a pure function over `CodeServer` +
    // `CodePath`). This exercises the core status logic (not_loaded, loaded,
    // removed, modified) without the overhead of a full `ProcessBifCtx`.
    //
    // OTP source: `lib/kernel/src/code.erl:2093-2119` (module_status/2).
    // -----------------------------------------------------------------------

    /// Build a minimal (Arc<DreamModule>, Arc<ModuleRepr>) pair for testing.
    fn make_code_module(
        name: &str,
        md5: [u8; 16],
    ) -> (
        std::sync::Arc<dreamvm_ir::DreamModule>,
        std::sync::Arc<dreamvm_loader::ModuleRepr>,
    ) {
        use dreamvm_atom_table::AtomTable;
        use dreamvm_ir::{DreamModule, FunctionIr, Label};
        use dreamvm_loader::ModuleRepr;
        use erly_symbols::Atom;
        use std::collections::HashMap;
        use std::sync::Arc;

        let eatom = Atom::from_utf8(name.as_bytes()).expect("ascii atom");
        let at = AtomTable::default();
        let idx = at.intern(name).expect("intern");
        let dm = Arc::new(DreamModule::with_defaults(
            idx.clone(),
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            HashMap::new(),
        ));
        let repr = Arc::new(ModuleRepr {
            name: eatom,
            atoms: vec![],
            exports: vec![],
            imports: vec![],
            locals: vec![],
            functions: vec![],
            literals: vec![],
            line_table: None,
            attributes: None,
            compile_info: None,
            md5,
        });
        (dm, repr)
    }

    // code_module_status: module not in registry -> `not_loaded`
    //
    // OTP rule: `is_loaded(M) == false -> not_loaded`
    // (code.erl:2094).
    #[test]
    fn code_module_status_not_loaded_for_unknown_module() {
        let cs = dreamvm_code_server::CodeServer::new();
        let cp = dreamvm_code_server::CodePath::new();
        let name = erly_symbols::Atom::from_utf8(b"does_not_exist").unwrap();
        assert_eq!(
            code_module_status(&name, &cs, &cp),
            "not_loaded",
            "module not in registry must report not_loaded"
        );
    }

    // code_module_status: loaded module with no source_path (preloaded) -> `loaded`
    //
    // OTP rule: `{file, preloaded} -> loaded`
    // (code.erl:2096). No source_path recorded = treated as preloaded.
    #[test]
    fn code_module_status_loaded_for_preloaded_module() {
        let mut cs = dreamvm_code_server::CodeServer::new();
        let cp = dreamvm_code_server::CodePath::new();
        let md5 = [1u8; 16];
        let (dm, repr) = make_code_module("myapp", md5);
        cs.load_module(dm, repr);
        // No source_path set -- module was "preloaded" or via load_binary with no path.
        let name = erly_symbols::Atom::from_utf8(b"myapp").unwrap();
        assert_eq!(
            code_module_status(&name, &cs, &cp),
            "loaded",
            "loaded module with no source_path must report loaded (preloaded semantics)"
        );
    }

    // code_module_status: loaded module with source_path, not on code path -> `removed`
    //
    // OTP rule: `which(M, PathFiles) == non_existing -> removed`
    // (code.erl:2107-2108). Module has a recorded path but the .beam file
    // no longer appears on the current code path.
    #[test]
    fn code_module_status_removed_when_beam_not_on_path() {
        let mut cs = dreamvm_code_server::CodeServer::new();
        let cp = dreamvm_code_server::CodePath::new(); // empty path -- no .beam anywhere
        let md5 = [2u8; 16];
        let (dm, repr) = make_code_module("orphan", md5);
        cs.load_module(dm, repr);
        // Record a non-existent source_path so the status check enters the
        // "has a path" branch (rule 4 in code.erl).
        let name = erly_symbols::Atom::from_utf8(b"orphan").unwrap();
        cs.set_source_path(&name, std::path::PathBuf::from("/no/such/dir/orphan.beam"));
        assert_eq!(
            code_module_status(&name, &cs, &cp),
            "removed",
            "loaded module whose .beam is not on the current code path must report removed"
        );
    }

    // code_module_status: loaded module, file present and MD5 matches -> `loaded`
    // code_module_status: loaded module, file present but MD5 differs  -> `modified`
    //
    // OTP rules (code.erl:2109-2119):
    //   - `module_changed_on_disk/2` compares `erlang:get_module_info(M, md5)` vs
    //     `beam_file_md5/2`; DREAM compares `ModuleRepr::md5` vs the parsed
    //     on-disk file's MD5.
    //
    // We use the real `factorial.beam` fixture as the on-disk file -- its MD5
    // is computed by `parse_beam` and compared against what the registry holds.
    // Loading the same bytes into the registry gives `loaded`; using a different
    // MD5 (all-zeros) gives `modified`.
    #[test]
    fn code_module_status_loaded_and_modified_against_real_fixture() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let repr_from_disk = dreamvm_loader::parse_beam(bytes).expect("parse_beam");
        let disk_md5 = repr_from_disk.md5;

        // `fixture_path` returns the full path including `.beam`; we need the
        // parent directory so CodePath::which can locate the file.
        let beam_path = dreamvm_test_fixtures::fixture_path("factorial");
        let fixture_dir = beam_path.parent().expect("fixture dir");

        let mut cs = dreamvm_code_server::CodeServer::new();
        let mut cp = dreamvm_code_server::CodePath::new();
        cp.add_pathz(fixture_dir.to_path_buf());

        // Case 1: registry holds the same MD5 as the disk file -> `loaded`.
        {
            let (dm, repr_same) = make_code_module("factorial", disk_md5);
            cs.load_module(dm, repr_same);
            let name = erly_symbols::Atom::from_utf8(b"factorial").unwrap();
            cs.set_source_path(&name, beam_path.clone());
            assert_eq!(
                code_module_status(&name, &cs, &cp),
                "loaded",
                "matching MD5 must report loaded"
            );
        }

        // Case 2: stale generation -- registry MD5 differs from disk -> `modified`.
        // Soft-purge the old slot (case 1 produced curr), then load with
        // a zeroed MD5 to simulate a stale in-memory copy.
        {
            let stale_md5 = [0u8; 16];
            let (dm2, repr2) = make_code_module("factorial", stale_md5);
            let process_table = dreamvm_process::ProcessTable::new(std::sync::Arc::new(
                dreamvm_atom_table::AtomTable::default(),
            ));
            let name = erly_symbols::Atom::from_utf8(b"factorial").unwrap();
            // After case 1 there is only one generation (curr). Load again
            // to promote it to old, then purge old before loading the stale.
            let (dm_tmp, repr_tmp) = make_code_module("factorial", disk_md5);
            cs.load_module(dm_tmp, repr_tmp); // curr -> old; stale is now curr's successor
            cs.soft_purge(&name, &process_table); // clear old
            cs.load_module(dm2, repr2); // load stale MD5 as curr
            cs.set_source_path(&name, beam_path.clone());
            assert_eq!(
                code_module_status(&name, &cs, &cp),
                "modified",
                "differing MD5 must report modified"
            );
        }
    }

    // -----------------------------------------------------------------------
    // code:objfile_extension/0 -- CT startup unblock (B3).
    //
    // Verifies that `dispatch_code_bif` intercepts `objfile_extension/0` and
    // returns the charlist `".beam"`.  The charlist is what
    // `test_server:init_target_info/0` pattern-matches on:
    //   `[$.|Emu] = code:objfile_extension()`
    // so the first character must be `$.` (46) and the rest is `"beam"`.
    //
    // OTP source: `erts/preloaded/src/init.erl:1843-1845`
    //   `objfile_extension() -> ".beam".`
    // `lib/kernel/src/code.erl:541-542` delegates to `init:objfile_extension/0`.
    // -----------------------------------------------------------------------

    #[test]
    fn dispatch_code_bif_objfile_extension_returns_dot_beam_charlist() {
        use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
        use dreamvm_code_server::{CodePath, CodeServer};
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let atom_table = std::sync::Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);
        let process_bif_table = ProcessBifTable::new();
        let mut process = Process::new(caller_pid);

        let mut code_server = CodeServer::new();
        let mut code_path = CodePath::new();
        let bif_resolver = BifTable::new();
        let init_args = InitArgs::new();

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.code_server = Some(&mut code_server);
        ctx.code_path = Some(&mut code_path);
        ctx.init_args = Some(&init_args);

        let result = dispatch_code_bif(
            &mut process,
            &mut ctx,
            "objfile_extension",
            0,
            &bif_resolver,
        );

        let Some(Ok(term)) = result else {
            panic!("dispatch_code_bif must intercept objfile_extension/0, got {result:?}");
        };

        // Collect the charlist into a Rust String.
        let mut chars = Vec::new();
        let mut cur = term;
        loop {
            match cur.into_repr() {
                Repr::Nil => break,
                Repr::Cons(cell) => {
                    let (h, t) = *cell;
                    let Repr::Int(codepoint) = h.into_repr() else {
                        panic!("charlist element must be Int");
                    };
                    chars.push(codepoint as u8 as char);
                    cur = t;
                }
                other => panic!("unexpected repr in charlist: {other:?}"),
            }
        }
        let s: String = chars.into_iter().collect();
        assert_eq!(
            s, ".beam",
            "code:objfile_extension/0 must return charlist \".beam\""
        );
    }

    // -----------------------------------------------------------------------
    // code:ensure_modules_loaded/1 -- plural list form (escript/io_lib unblock).
    //
    // B2 from docs/process/escript-verify-investigation.md: io_lib:format/2
    // calls `code:ensure_modules_loaded([io_lib_format, io_lib_pretty, string,
    // unicode])` on every invocation.  Without this intercept the call falls
    // through to code.beam which tries to contact the code_server gen_server
    // (not running in DREAM's single-shot path) and raises `undef`.
    //
    // OTP source: lib/kernel/src/code.erl:1319-1347 (ensure_modules_loaded/1).
    // -----------------------------------------------------------------------

    // Successful case: all listed modules are on the code path -> `ok`.
    //
    // Uses `factorial` and `arith` fixtures (both in the test-fixtures dir).
    // The `arith` module is listed twice to verify the OTP behaviour that
    // already-loaded modules are silently skipped rather than counted as
    // errors.
    #[test]
    fn dispatch_code_bif_ensure_modules_loaded_returns_ok_for_known_modules() {
        use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
        use dreamvm_code_server::{CodePath, CodeServer};
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let atom_table = std::sync::Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);
        let process_bif_table = ProcessBifTable::new();
        let mut process = Process::new(caller_pid);

        let mut code_server = CodeServer::new();
        let mut code_path = CodePath::new();
        let fixture_dir = dreamvm_test_fixtures::fixture_path("factorial")
            .parent()
            .expect("fixture dir")
            .to_path_buf();
        code_path.add_pathz(fixture_dir);
        let bif_resolver = BifTable::new();
        let init_args = InitArgs::new();

        // Build the argument: [factorial, arith, arith] -- arith repeated to
        // exercise the already-loaded short-circuit on the second occurrence.
        let mk_atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap());
        let nil = Term(Repr::Nil);
        let list = Term(Repr::Cons(Box::new((
            mk_atom("factorial"),
            Term(Repr::Cons(Box::new((
                mk_atom("arith"),
                Term(Repr::Cons(Box::new((mk_atom("arith"), nil)))),
            )))),
        ))));

        process.x_regs[0] = list;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.code_server = Some(&mut code_server);
        ctx.code_path = Some(&mut code_path);
        ctx.init_args = Some(&init_args);

        let result = dispatch_code_bif(
            &mut process,
            &mut ctx,
            "ensure_modules_loaded",
            1,
            &bif_resolver,
        );

        let Some(Ok(term)) = result else {
            panic!("dispatch_code_bif must intercept ensure_modules_loaded/1, got {result:?}");
        };
        assert!(
            matches!(term.0, Repr::Atom(ref a) if a.atom().as_str() == "ok"),
            "ensure_modules_loaded with known modules must return ok, got {term:?}"
        );
    }

    // Error case: list contains a module not on the code path -> {error, [{ghost_module, nofile}]}.
    //
    // Already-loaded modules before the ghost are loaded successfully; the
    // ghost (non-existent) produces a `nofile` entry in the error list; the
    // return value is `{error, [{ghost_module, nofile}]}`.
    #[test]
    fn dispatch_code_bif_ensure_modules_loaded_returns_error_for_unknown_module() {
        use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
        use dreamvm_code_server::{CodePath, CodeServer};
        use dreamvm_process::{ProcessTable, SpawnOpts};

        let atom_table = std::sync::Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(std::sync::Arc::clone(&atom_table));
        let caller_erl_pid = process_table.spawn(SpawnOpts::default());
        let caller_pid = Pid::new(caller_erl_pid);
        let process_bif_table = ProcessBifTable::new();
        let mut process = Process::new(caller_pid);

        let mut code_server = CodeServer::new();
        let mut code_path = CodePath::new();
        let fixture_dir = dreamvm_test_fixtures::fixture_path("factorial")
            .parent()
            .expect("fixture dir")
            .to_path_buf();
        code_path.add_pathz(fixture_dir);
        let bif_resolver = BifTable::new();
        let init_args = InitArgs::new();

        // [factorial, ghost_module_does_not_exist] -- first loads, second fails.
        let mk_atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap());
        let nil = Term(Repr::Nil);
        let list = Term(Repr::Cons(Box::new((
            mk_atom("factorial"),
            Term(Repr::Cons(Box::new((
                mk_atom("ghost_module_does_not_exist"),
                nil,
            )))),
        ))));

        process.x_regs[0] = list;

        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        ctx.code_server = Some(&mut code_server);
        ctx.code_path = Some(&mut code_path);
        ctx.init_args = Some(&init_args);

        let result = dispatch_code_bif(
            &mut process,
            &mut ctx,
            "ensure_modules_loaded",
            1,
            &bif_resolver,
        );

        let Some(Ok(term)) = result else {
            panic!("dispatch_code_bif must intercept ensure_modules_loaded/1, got {result:?}");
        };

        // Expect {error, [{ghost_module_does_not_exist, nofile}]}.
        let Repr::Tuple(ref elems) = term.0 else {
            panic!("expected {{error, [...]}} tuple, got {term:?}");
        };
        assert_eq!(elems.len(), 2, "expected 2-tuple");
        assert!(
            matches!(elems[0].0, Repr::Atom(ref a) if a.atom().as_str() == "error"),
            "first element must be error atom"
        );
        // The error list must contain exactly one entry: {ghost_module_does_not_exist, nofile}.
        let Repr::Cons(ref cell) = elems[1].0 else {
            panic!("error list must be non-empty, got {:?}", elems[1]);
        };
        let Repr::Tuple(ref err_pair) = cell.0.0 else {
            panic!("error entry must be a tuple, got {:?}", cell.0);
        };
        assert_eq!(err_pair.len(), 2, "error entry must be a 2-tuple");
        assert!(
            matches!(err_pair[0].0, Repr::Atom(ref a) if a.atom().as_str() == "ghost_module_does_not_exist"),
            "error entry module must be ghost_module_does_not_exist"
        );
        assert!(
            matches!(err_pair[1].0, Repr::Atom(ref a) if a.atom().as_str() == "nofile"),
            "error entry reason must be nofile"
        );
        // The tail of the error list must be nil (exactly one error).
        assert!(
            matches!(cell.1.0, Repr::Nil),
            "error list must have exactly one entry"
        );
    }
}
