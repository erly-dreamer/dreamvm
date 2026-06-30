# Interpreter dispatch levers -- mostly spent (residual-narrowing only)

- **Lever**: interpreter dispatch encoding + mechanism -- superinstructions, IR
  instruction-count reduction, switch->threaded dispatch.
- **Branch**: `perf/dispatch-levers`
- **Status**: **MOSTLY EXHAUSTED** -- residual-narrowing only; reframe-confirming,
  not bar-closing. Recorded here so we do NOT re-tread the dead ends.

## Current state (the dead ends, cited)

Dispatch = a `match` over the ~592-variant `Instruction` enum
(`dreamvm-ir/src/lib.rs:239`); hot path `Dispatcher::run` -> `dispatch_instr`
(`dreamvm-interp/src/lib.rs:9896`, match at `:9932`/`:10121`); C14 hot/cold split
routes ~19 hot opcodes inline, ~105 rare arms to `dispatch_cold`. State lives
behind `&mut Dispatcher` -- **pointer-resident, not register-resident**, the fact
that kills the classic threaded-code win.

Already tried and REVERTED/CLOSED (see `dreamvm-interp.md` "Gate-2 dispatch",
`docs/design/threaded-dispatch-feasibility.md`, 2026-06-14):
- **superinstructions** -- cut dispatch count ~9% but **regressed fib +8-19%**
  by perturbing LLVM's layout of the inlined match (the C12-C16 codegen ceiling).
- **Move-elim** -- CLOSED; erlc already coalesces, zero moves on the real corpus.
- **operand pre-resolution** -- DONE.
- **switch->threaded** -- measured a **regression**: stable fn-ptr table ~3.2-3.6x
  slower, nightly `become` ~1.4-1.8x slower at 256 variants (state reloaded from
  memory per handler; the indirect jumps still index one shared table). `become`
  is also nightly-only (E0554 on the 1.92 pin).

## Hypothesis (what little remains, stable Rust)

No v0.6/v0.7-scoped interpreter lever reaches 1.5x on fib (confirmed). The
*narrowing* levers still untried may buy single-digit-to-~2x on dispatch-bound
classes WITHOUT growing the hot match:
1. **Out-of-band superinstruction fusion** -- fuse the top hot pair via
   `dispatch_cold` / a load-time pre-pass so the inlined hot match's layout is
   NOT perturbed (the prior attempt failed precisely by growing the inline
   match). Recover the ~9% count cut without the +8-19% layout regression.
2. **Batched reduction / should_yield check** -- charge + test every N
   instructions instead of every one; must preserve preemption-fairness +
   GC-safepoint boundaries exactly (differential-oracle gate).
3. **Branch-free two-immediate arith fast path** for the `GcBif2` hot arm,
   skipping the general `eval_operand` clone path (`:21718`).

## Sub-chunks

- **(S)** batched `should_yield`/reduction check behind a `CostModel` knob;
  differential-oracle the preemption + self-GC boundaries unchanged.
- **(S)** branch-free two-immediate arith fast path; criterion fib28.
- **(M)** out-of-band superinstruction fusion (load-time pre-pass + cold-routed
  fused handler), one pair, criterion-gated against the C12-C16 regression.
- **(L, DEFERRED -- JIT-adjacent)** register-resident hot-state refactor (move
  `ip`/slice-base/`fcalls` out of `&mut self`) -- the prerequisite the
  feasibility doc names before threaded dispatch could EVER win. Only worth it as
  a JIT-adjacent change; see [[jit-tier2]].

## Attribution target

`perf-throughput.sh` (fib/gen_server/sieve) + criterion fib28/list_walk; in-VM
reduction counters (no `perf` on the dev box). **Dispatch-count is NOT a
wall-clock proxy in this loop (the C12-C16 lesson)** -- every chunk
criterion-gated, not count-gated.

## Risks

Codegen fragility (count != wall-clock). Preemption/GC-safepoint correctness on
the batched-yield chunk.

## Dependencies / sequencing

None new. Feeds the ADR 0019/0020 reframe + arms the JIT trigger ([[jit-tier2]])
by being the "interpreter levers exhausted" evidence. Low priority for v0.7 -- the
real ceiling-raiser is the JIT.

## Safe/unsafe

Fully safe stable Rust. Threaded dispatch (`become`) is nightly/unstable (NO-GO
on the 1.92 pin, a channel move larger than gated unsafe, and a measured
regression anyway). No unsafe sought.
