# JIT S3b -- loops + recursion region formation

- **Lever**: let LOOPING / RECURSIVE functions form a JIT region, so the JIT stops
  being confined to loop-free non-recursive leaves (S3a) and becomes a general win.
  All Erlang iteration is tail recursion, so this is the coverage that matters.
- **Branch**: `perf/jit-s3b`

## Increment 1 (LANDED 2026-07-01): self-tail recursion as a native loop

A self-tail-recursive function -- `loop(N, Acc) -> Acc when done; loop(N, Acc) ->
loop(N-1, Acc')` -- is the universal BEAM loop idiom. It lowers to a `CallOnly`
(tail call) targeting the function's own entry. S3a rejected it three ways (the
`unsupported_name` `CallOnly` reject + the `region_inlinable` cycle guard +
`compile_function` -> `interpreter_only`). Increment 1 turns that self `CallOnly`
into a **native backedge** with a reduction-yield.

### The design (crux: yield from native code)

A native loop MUST yield when its reduction budget is spent or it starves the
scheduler. The interpreter yields at call boundaries (`AtCallBoundary::should_yield`
= `fcalls <= 0`), returning `InterpError::Yielded { resume_ip }`; the scheduler
saves `task.interp.ip`, re-enqueues Runnable, and next slot resets `fcalls` +
resumes. The JIT replicates this exactly:

- **Backedge codegen** (`emit_instrs`): the self `CallOnly` lowers to `load
  frame.fcalls; sub iter_cost; store; brif (<= 0) -> yield_block else -> loop
  header`. The loop header is the head's own entry-label block, NOT sealed on first
  encounter (the backedge adds a predecessor; `seal_all_blocks` closes it). No phi
  nodes: X regs are memory (shim-accessed, never SSA-resident), so the backedge
  re-reads the updated loop state for free. `frame.fcalls` offset via `offset_of!`.
- **Yield ABI**: a new `JITFRAME_YIELD` status; `execute_jit` threads the process's
  live `fcalls` in and writes it back (on OK/YIELD, NOT on deopt -- the re-run
  charges its own reductions), returning `LeafJitOutcome::{Ran, Yielded}`. The seam
  (`op_call` / `op_call_only` / `op_call_ext`) has a `Yielded` arm that returns
  `Err(InterpError::Yielded { resume_ip: self.process.ip })`, leaving `ip` on the
  call so re-dispatch re-enters the JIT and resumes from the X bank -- one
  interpreted iteration per yield, negligible.
- **Scope fence** (`region_inlinable`): admit the `CallOnly` ONLY when it targets
  THIS head (inline depth 1, matching arity) AND the Y-stack is provably empty at
  the backedge (`y_open == 0`) -- the region-local scratch Y is not preserved across
  a yield, so a loop-carried Y frame would be lost. Covers the classic X-reg-only
  accumulator loop; anything else deopts. Mutual/general recursion stays rejected
  (S3b increment 2+, needs the S3d native-call stack). GC is safe: the yield point
  is slot-boundary (X regs are roots, Y empty), and the reduction-yield bounds
  allocation between GC-safe points.

### Validation

- **Correctness** (committed, `tests/compile_and_run.rs`):
  `s3b_self_tail_loop_jit_compiles_and_matches_interpreter` -- `gc_stress:run/2` (a
  self-tail accumulator loop) now JIT-COMPILES (not `interpreter_only`) and its
  result matches the interpreter over N=100k (hundreds of yield/resume cycles).
- **The safety property** (committed): `s3b_self_tail_loop_yields_on_a_spent_budget`
  -- driving the real hook with a reduction budget of 1 returns `Yielded` on the
  first iteration, not `Ran`. Without the reduction-yield this would run to
  completion (the starvation regression it guards).
- **End-to-end** (`dream run`, unsafe-jit release): `count:run(1e6,0)=500000500000`
  and `count:run(2e7,0)` correct -- thousands of scheduler yield/resume cycles.
  Fairness proven on a SINGLE scheduler: a 200M-iteration JIT'd loop + a sibling ->
  the sibling runs DURING the loop ("FAIR"), so the JIT loop does not monopolise
  the scheduler (a non-yielding loop would report "STARVED").
- **Win**: `count:run(2e7)` is **~28% faster** than the interpreter (1160ms vs
  1609ms) -- the FIRST time the JIT is a win on a looping workload (was
  `interpreter_only` before). Modest because the loop body still calls per-op shims
  (compare / add / sub); Tier-2 (unbox `Term`) is what pushes it further.
- No regression: equivalence 70 + interp unsafe-jit + full workspace default green.

### iter_cost fidelity (follow-up, not a correctness risk)

The per-iteration reduction charge is the head slice length (a conservative proxy
under the uniform cost model). Fairness holds for any positive charge; reduction
PARITY with the interpreter (statistics(reductions)) is approximate until
`iter_cost` = the executed body op count. Refine with a reduction-parity oracle.

## Increments 2+ (NOT yet done)

- **Mutual tail recursion** (a -> b -> a) + **general non-tail recursion** (fib):
  need the S3d native JIT->JIT call stack (built + gated) as the recursion
  foundation. The `Call` cycle guard stays until then.
- **Loop-carried Y frames**: lift the `y_open == 0` fence (process-owned,
  GC-visible Y across the yield).
- **`young_alloc_pressure` at the backedge**: mirror the interpreter's mid-slot
  alloc-pressure yield (a single thread-local read) to bound peak young-gen for a
  heavy-allocating loop body. The reduction-yield already bounds it; this tightens
  peak memory.
- **The inline-vs-native policy fast-follow** (folded from #29): inline-when-fits +
  native-call only as the over-budget/recursion safety valve + a raised
  `S3_INLINE_BUDGET`, measured on a multi-hot-function region workload.
