# dreamvm-interp

Status: ready
Milestone: v0.1
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The bytecode interpreter -- DREAM's sole execution backend for v0.1 through
v0.3. v0.1 is the simplest threaded interpreter: one process (the main OS
thread), no scheduler (single-process, synchronous dispatch loop), no GC
pressure (factorial fits in a small heap stub), and synchronous BIF dispatch
through `dreamvm-bif-erlang`'s registry. Reduction counting is present but
not driving preemption; with a single process there is nothing to yield to.
v0.2 grows the generic `Dispatcher<P: SchedulingPolicy>` to a second pool
(ThroughputPolicy), adds the scheduler that reduction-zero yields into, and
connects the heap stub to `dreamvm-gc`. v0.4 adds a parallel execution path
via `dreamvm-jit-cranelift`; the interpreter stays as the fallback for
un-JIT'd functions and unsupported opcodes.

## Scope

- **`pub struct Process`** -- the per-process interpreter state.
  v0.1 fields are direct (no `SchedulingPolicy` generic at v0.1; the
  generic shape lands at v0.2 when a second pool exists to validate
  the abstraction):
  - `pid: Pid` -- process identity; assigned at process creation.
  - `x_regs: Vec<Term>` -- X-register file; fixed 1024-slot
    allocation matching BEAM's register count per decision-deck #4.
    A `Vec<Term>` rather than `[Term; 1024]` because `Term` is not
    `Copy` (the v0.1 boxed-tagged representation owns heap fields
    for `Cons` / `Tuple`); the allocation is one-shot at process
    construction. Out-of-bounds writes return
    `InterpError::RegisterOutOfBounds`.
  - `y_stack: Vec<Term>` -- Y-register stack (stack-frame locals;
    `Allocate` pushes, `Deallocate` pops).
  - `call_stack: Vec<ReturnFrame>` -- call-return stack pushed on
    `Call`, popped on `Return`. v0.1 `ReturnFrame` holds just the
    return IP; Y-register frames live separately on `y_stack`.
  - `fcalls: i32` -- reduction counter. Decremented by 1 per
    instruction (uniform cost at v0.1). Reaches zero only in
    long-running programs; v0.1 has no scheduler to yield into but
    the field and decrement are present so v0.2 can attach the yield
    path without changing the `Process` layout. Initial value 4000
    matches BEAM's default.
  - `ip: usize` -- instruction pointer: offset into
    `DreamModule::instructions`. Direct flat-stream indexing per the
    `DreamModule` shape (see `dreamvm-ir`).

- **Forward compatibility** -- The `ProcessImpl<P: SchedulingPolicy>`
  / `RegisterFile` / `InstructionPointer` shapes referenced in
  decision-deck #4 are not present at v0.1; they land at v0.2 when
  `ThroughputPolicy` arrives to validate the generic abstraction.
  v0.1 ships the simplest shape that runs factorial; the v0.2
  refactor reshapes `Process` without changing the `dreamvm` public
  surface (the `Vm` handle insulates downstream callers).

- **`pub fn run(process: &mut Process, module: &DreamModule, bif_table: &BifTable, atom_interner: &dyn AtomInterner) -> Result<Term, InterpError>`**
  -- the dispatcher entry point. Drives the inner loop until the
  top-level function returns normally or an unhandled exception
  propagates to the top. Takes the BIF table and atom interner by
  reference so BIF dispatch and atom comparisons inside opcode arms
  do not need to re-resolve them per instruction. Returns the value
  in `X[0]` on normal return.

- **`pub fn call_function(module: &DreamModule, function: AtomIndex, args: &[Term], bif_table: &BifTable, atom_interner: &dyn AtomInterner) -> Result<Term, InterpError>`**
  -- entry helper used by `dreamvm::Vm::call`. Constructs a fresh
  `Process`, loads `args` into `X[0..]`, sets the IP to the named
  function's entry label, and calls `run`. Returns
  `InterpError::FunctionNotFound` if the (name, arity) tuple is not
  exported.

- **The dispatcher loop** -- the inner hot path inside `run`:
  1. Fetch: `module.instructions.get(process.ip)` -- direct array
     index into `DreamModule::instructions`; no secondary operand
     dispatch (per decision-deck #5 fixed-size encoding).
  2. Reduce: `process.fcalls -= 1` -- uniform cost per instruction at v0.1.
     No `CostModel` trait at this layer; v0.1 has only `LatencyPolicy` with
     uniform cost=1. The trait-based cost model lands at v0.2 with the
     second pool (`ThroughputPolicy`).
  3. Yield check: `P::YieldStrategy::should_yield(process.fcalls)` --
     inlined dead code at v0.1 (`LatencyPolicy`'s `NoYield` variant);
     shape present so v0.2 can wire in the scheduler return path.
  4. Execute: `match instr { ... }` -- one arm per opcode; each arm
     mutates `process` in place or advances IP.
  5. Trap check: `RunResult::Trap` arm present; unused at v0.1 (no
     trapping BIFs in the factorial path, no scheduler to resume into).
     Shape present for v0.2's `#[bif(trapping)]` BIFs.

- **Per-opcode implementations** for the v0.1 opcode set (cross-reference
  `docs/crates/dreamvm-ir.md` for operand shapes):
  - `Move { src, dst }` -- copy `src` value into `dst` register.
  - `GcBif2 { fail, live, bif, a, b, dst }` -- synchronous BIF dispatch:
    resolve `bif: BifRef` via `dreamvm-bif-erlang`'s registry; call with
    `(a, b)`; on `Ok(v)` write `v` to `dst`; on `Err(Exception)` branch to
    `fail` label (or propagate if `fail` is the no-fail sentinel Label(0)).
  - `IsEqExact { fail, a, b }` -- exact-equality guard; branches to `fail`
    if `a != b` under BEAM term equality.
  - `SelectVal { src, fail, cases }` -- linear scan of `cases` for a
    value matching `src`; jump to the matching label or `fail`.
  - `Call { arity, label }` -- push `(FunctionIndex, IP+1)` onto the call
    stack; set IP to `label`; decrement `fcalls` by the call-cost factor.
  - `CallOnly { arity, label }` -- tail call: reuse current stack frame;
    jump IP to `label` without pushing a return address.
  - `Return` -- pop the call stack; restore caller's IP. At the top frame,
    exits the loop and returns `process.registers.x[0]` as the result.
  - `Allocate { stack_need, live }` -- grow the Y-register frame by
    `stack_need` slots; save the continuation pointer.
  - `Deallocate { n }` -- release `n` Y-register slots; restore the
    continuation.
  - `IsInteger { fail, src }` -- type-test guard; branches to `fail` if
    `src` is not `Repr::Int(_)`.
  - `FuncInfo { module, function, arity }` -- no-op at v0.1 (function
    header marker; populates the error-info frame at v0.2 when stack
    traces are wired through).
  - `CallExt { arity, dest }` -- non-tail external call dispatching to a
    registered BIF. BIFs execute inline (synchronous Rust call returning
    `Result<Term, Exception>`); no return frame is pushed because control
    returns directly after the `dispatch()` call. After the BIF returns
    `Ok(v)`, `X[0] = v` and the interpreter pops the current return frame
    (same as `Return`). Non-BIF external targets return
    `UnsupportedInstruction`.
  - `CallExtOnly { arity, dest }` -- tail external call; identical BIF
    dispatch path as `CallExt` (same inline-return semantics). No return
    frame pushed or consumed beyond the existing stack top.

- **`pub enum InterpError`** -- the error type returned from `run`. Variants:
  - `Exception(Exception)` -- an `erlang:error/1` or similar BIF raised an
    exception that reached the top of the call stack with no enclosing
    `try`. Wraps the `dreamvm_error::Exception` value.
  - `UnsupportedInstruction(String)` -- the dispatcher encountered an IR
    opcode with no match arm (unreachable in a correctly lowered module;
    defensive fallthrough) or a `CallExt` targeting a non-BIF external.
  - `InstructionPointerOutOfRange { ip }` -- IP advanced out of bounds;
    indicates an IR consistency bug.
  - `InvalidLabel(Label)` -- a branch or call targeted a label not present
    in the module's `label_offsets` table.
  - `GuardFailedNoBranch` -- a type-test or equality guard failed but the
    `fail` field was `Label::NO_FAIL` (sentinel 0); indicates a malformed
    module where a guard has no fallback path.
  - `RegisterOutOfBounds { reg }` -- a register index exceeded the
    allocated file. X-registers are bounded by `X_REG_COUNT` (1024);
    Y-registers by the current frame size. Per `resilience.md` fail-fast
    invariant: a correct IR never generates these accesses.
  - `FunctionNotFound { name, arity }` -- `call_function` could not find
    the named function in `module.functions`.
  - `HeapExhausted` -- deferred to v0.2 with `dreamvm-gc`. The v0.1 stub
    heap does not actually allocate or fail; this variant is not reachable
    at v0.1 and is intentionally absent from the implementation until
    `dreamvm-gc` lands.

- **Exception propagation** -- when a BIF returns `Err(Exception)`, the
  dispatcher checks the opcode's `fail` label: non-zero branches there
  (guard failure); `Label(0)` (`Label::NO_FAIL`) means no catch point and
  the exception propagates. At v0.1 there is no `Try`/`TryCaseEnd` opcode;
  an uncaught exception unwinds the entire call stack and surfaces as
  `Err(InterpError::Exception(_))` from `run`.

## Out of scope

### Out of domain

- **Process spawning, mailboxes, message passing** -- `dreamvm-process` and
  `dreamvm-mailbox` (v0.2). `dreamvm-interp` owns the single-process
  dispatch loop; multi-process lifecycle sits above it.
- **Scheduler and run queues** -- `dreamvm-sched` (v0.2). The reduction
  counter and yield-check shape exist at v0.1 but the scheduler that acts
  on a `Yield` return is not here.
- **Garbage collection** -- `dreamvm-gc` (v0.2). `dreamvm-interp` owns a
  `Heap` stub for v0.1; full generational copying and the allocator
  interface belong to `dreamvm-gc`.
- **Links, monitors, exit signals** -- `dreamvm-process` (v0.2+).
- **JIT execution** -- `dreamvm-jit-cranelift` (v0.4). Interpreter and JIT
  share the IR but have separate execution backends; the interpreter is the
  fallback when JIT is absent or a function has not been compiled.
- **Hot reload / code versioning** -- `dreamvm-code-server` (v0.3+).

### Deferred (with engineering reason)

- **Reduction-count oracle** (v0.2) -- the exact reduction delta for each
  fixture vs C BEAM is not yet pinned; only the direction (fcalls decreases)
  is asserted. *Engineering reason:* the reduction count depends on the
  interpreter's cost model, which is uniform-cost-1 at v0.1; exact count
  assertions would be brittle until `ThroughputPolicy` and per-instruction
  costs land at v0.2. The return-value and exception oracle entries are
  live (C2 delivered; see `crates/dreamvm-interp/tests/oracles/interp_oracle.toml`).
- **Trait-based cost model (`P::CostModel::cost`)** (v0.2) -- v0.1 uses
  uniform cost=1 per instruction. The `CostModel` trait and per-BIF cost
  deduction land when `ThroughputPolicy` arrives at v0.2. *Engineering
  reason:* the trait is not needed before a second policy exists.
- **`HeapExhausted` error variant** (v0.2) -- the v0.1 stub heap does not
  allocate or fail; `HeapExhausted` has no reachable trigger path until
  `dreamvm-gc` integration at v0.2. *Engineering reason:* adding an
  unreachable variant adds noise; it lands alongside the allocator.
- **Per-pool monomorphized dispatcher** (v0.2) -- v0.1 hardcodes
  `LatencyPolicy` under the `pub type Process` alias; the generic
  `Dispatcher<P>` opens up when `ThroughputPolicy` lands at v0.2 and a
  second compiled body exists to validate the abstraction. *Engineering
  reason:* monomorphizing before a second consumer exists produces dead
  generic code with no correctness signal.
- **Trap-and-resume scheduler interaction** (v0.2) -- the `RunResult::Trap`
  shape is present at v0.1 but the scheduler that handles it and the
  `#[bif(trapping)]` macro are both v0.2 deliverables. *Engineering
  reason:* the full path cannot be correctness-tested without a scheduler.
- **Full BEAM opcode coverage** (v0.2-v0.5) -- v0.1 implements ~11 opcodes
  for the factorial path; the remaining BEAM core opcodes land
  incrementally in lockstep with `dreamvm-ir` lowering. *Engineering
  reason:* each opcode needs an IR variant, a fixture, and a differential
  oracle; untested stubs produce false coverage.
- **`Try`/`TryCaseEnd`/`Catch` opcodes and catch-block unwinding** (v0.2)
  -- catch blocks require the stack-frame layout to carry a catch index and
  the GC to trace it correctly. *Engineering reason:* factorial has no
  try/catch; implementing catch unwinding ahead of `dreamvm-gc` integration
  produces untestable code.

## Definition of done (v0.1)

- `Process`, `RegisterFile`, `InterpError` types defined and public.
- `run()` executes the factorial IR: `fact(20)` returns
  `Term::Int(2432902008176640000)`.
- All five v0.1 fixture modules exercised: `factorial`, `arith`, `compare`,
  `guards`, `exceptions`. Each fixture has at least one real-fixture test
  asserting a known return value.
- All v0.1 opcode arms covered by real-fixture tests; no arm is
  dead-unreachable untested code.
- Exception path tested: a `.beam` fixture calling `erlang:error(badarg)`
  with no enclosing catch propagates to `Err(InterpError::Exception(_))`
  from `run`.
- Reduction counter decrements on the factorial path: `fact(5)` reduces
  `process.fcalls` by a non-zero amount (asserted in isolation). The exact
  delta vs the C BEAM oracle is deferred to C2 (differential oracle pass).
- `InterpError` variant coverage: each variant driven by at least one test.
- Scope doc bumped to `Status: ready` after the release-readiness walk per
  ADR 0005.

## Performance budget

- **Dispatch overhead per instruction:** <50ns (x86-64, modern Linux).
  Interpreter regime; ~10-30 cycles expected. Competitive throughput comes
  at v0.4 JIT.
- **Factorial(20) end-to-end:** <500us. C BEAM is in single-digit
  microseconds; 500us is the "don't be embarrassing" bound.
- **Function call overhead (CallOnly path):** <100ns per tail call.
- **Benchmarks:** not measured at v0.1. The `criterion`-based harness
  under `crates/dreamvm-interp/benches/` and the
  `cargo xtask gen-bench-baseline` subcommand land at v0.2 when the
  generic `Dispatcher<P>` shape is in place and a per-pool monomorphized
  body exists to compare against. The numeric targets above are
  projections from the interpreter regime (dispatch overhead bounded by
  the per-opcode `match` arm cost); they are not measured budgets.

## Test strategy

- **Real fixtures:** `factorial.beam`, `arith.beam`, `compare.beam`,
  `guards.beam`, `exceptions.beam` from `dreamvm-test-fixtures`. Each
  fixture exercises a distinct slice of the v0.1 opcode set via
  `call_function` with known inputs and asserted return values.
- **Differential oracle:** per-fixture return value and exception class
  asserted against the committed C BEAM oracle (C2 delivered).
  Oracle committed under `crates/dreamvm-interp/tests/oracles/
  interp_oracle.toml`; `tests/oracle.rs` uses `dreamvm-test-harness`
  to run each entry through the full VM pipeline. Covers factorial,
  arith, and exceptions fixtures (10 entries). Reduction-count oracle
  entries deferred to v0.2; see Deferred section.
- **Unit tests for opcode arms:** each dispatcher arm covered by at least
  one happy-path and one error-path constructed-input test (e.g., `GcBif2`
  with a BIF returning `Err`).
- **InterpError variant coverage:** each variant driven by at least one test
  using constructed-input modules or real fixtures.
- **Property tests:** opcode-level invariants where applicable (`Move`
  idempotent, `IsEqExact` symmetric). Uses `proptest`. Deferred to v0.2
  (no `proptest` dependency wired at v0.1).

## Runtime stance

Synchronous by design. The dispatch loop is a hot path; per ADR 0002, the
runtime tier (layer 7+) is not sans-io. No `tokio`, no `async-std`, no
async functions in the dispatcher. BIF dispatch is synchronous in v0.1;
async BIFs are a v0.2+ concern handled by the trap-and-resume mechanism once
the scheduler exists.

## Dependencies

- `dreamvm-atom-table` (workspace dep). Atom identity resolution for
  runtime atom comparisons inside opcode arms.
- `dreamvm-error` (workspace dep). `Exception` type wrapped by
  `InterpError::Exception`; exception class taxonomy used in the
  exception propagation path.
- `dreamvm-ir` (workspace dep). `DreamModule`, `FunctionIr`,
  `Instruction`, `Register`, `Label` -- the IR the dispatcher consumes.
- `dreamvm-term` (workspace dep). `Term`, `Repr`, `Pid` -- the value
  currency throughout the dispatcher and register file.
- `dreamvm-bif-erlang` (workspace dep). The static `BIF_REGISTRY`
  resolved by `BifRef` at every BIF-dispatching opcode (`GcBif1`/`2`,
  `Bif1`/`2`, `CallExt`, `CallExtOnly`). v0.1 hand-rolled dispatcher;
  v0.2 `#[bif]` macro replacement keeps the call shape unchanged.

## Open questions

- **Call stack representation.** v0.1 uses `Vec<ReturnFrame>` on the
  `Process` (where `ReturnFrame` holds just the return IP). At v0.2 it
  must carry Y-register frames and catch indices; the right structure
  (separate stack vs. interleaved with Y per BEAM's unified model) must
  be settled before v0.2 GC integration so the collector can walk the
  stack as a root set.
- **`FuncInfo` stack frame population.** A no-op at v0.1; at v0.2 it must
  write `(module, function, arity)` into the call frame for stack-trace
  generation in `dreamvm-error`. The frame shape needs agreement with
  `dreamvm-error`'s scope before v0.2 starts.
