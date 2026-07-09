# R1: yield-state continuation-buffer pooling -- NEGATIVE result

Date: 2026-07-09. Lane R1 (see `docs/perf/ideal/reduction-model.md`).
Branch: `lane/yield-state-pooling` (experiment; do NOT land -- see verdict).

## Question

Each typed fused-recursion budget yield builds a `NativeRecursionYieldState`
whose `cont_stack: Vec<usize>` is freshly `to_vec()`-allocated from the live
continuation prefix, parked on the process as `NativeRecursionContinuation`,
then freed when resume/materialize/exit drops it. The reduction-model study
flagged `drop(NativeRecursionYieldState)` at 1.7-4% of mutual profiles and
hypothesised "the alloc+copy inside the yield path is likely larger". R1's
mission: make steady-state yields do zero allocator traffic by reusing the
continuation buffer across yield/resume cycles.

Verdict up front: the hypothesis does not hold for these workloads. Pooling
the buffer is allocator-neutral-to-slightly-worse and adds instructions. The
`drop` cost the study targeted is the `Arc<[NativeRecursionSite]>` atomic
refcount decrement, NOT the Vec free. DO NOT LAND. The real lever is named in
"Where the cost actually is" below.

## Chosen design (implemented, measured, recommended for revert)

Process-owned-via-thread-local pool, release-on-drop. Simplest safe shape; it
keeps the copy but removes the malloc/free:

- `dreamvm-interp`: a `thread_local!` free-list `CONT_BUFFER_POOL:
  RefCell<Vec<Vec<usize>>>` (const-init, cap `CONT_BUFFER_POOL_MAX = 16`).
  `pub fn acquire_cont_buffer()` pops a cleared buffer or allocates.
  `impl Drop for NativeRecursionYieldState` returns the buffer via
  `release_cont_buffer(mem::take(&mut self.cont_stack))`.
- `dreamvm-jit-cranelift`: `execute_jit`'s `JITFRAME_NATIVE_RECURSION_YIELD`
  arm draws the buffer from `acquire_cont_buffer()` and `extend_from_slice`s
  the live prefix, instead of `slice.to_vec()`.

Why thread-local and not a field on the process: the buffer is acquired in the
JIT crate (`execute_jit`) and released wherever the state drops (interp crate),
so it must be reachable from both. A per-thread pool is reachable from both,
matches the existing `JIT_SCRATCH_POOL` pattern, and is correct because a parked
state is only ever built/resumed/materialized/dropped on its owning scheduler
thread (the JIT hook is per-thread, never crosses threads).

No `unsafe` added (ADR 0009). The `to_vec` -> `extend_from_slice` swap keeps the
existing `from_raw_parts` read (unchanged safety contract). The len-sync hazard
of the reverted YIELDED_SCRATCH attempt (commit 621b929d) is avoided entirely:
this copies out as before, it does not move the JIT's raw-pointer-written buffer.

## Ownership story (correct, verified)

One release point handles every consumer, no double-return, no leak:

- Re-yield (fast-resume loop or scheduler round-trip): the new state is built
  with a freshly-acquired buffer; the previous state drops -> Drop releases its
  buffer. Two distinct buffers, two independent releases.
- Resume completes (`LeafJitOutcome::Ran`): `cont` drops at end of scope ->
  Drop releases.
- Materialize-to-interpreter (visibility boundary): `materialize_native_recursion`
  consumes `cont` by value; it drops at end -> Drop releases.
- Process exit while parked: `Option<NativeRecursionContinuation>` drops with the
  process -> state drops -> Drop releases (on the owning thread).

Clone: `NativeRecursionYieldState` derived `Clone`, but a grep of both crates
found ZERO whole-struct clone sites (every use is a borrow, a move, or a field
construction; `LeafJitOutcome` and `NativeRecursionContinuation` derive no
Clone). The derive was dead; removed. Removing it cannot break a derive
elsewhere -- `NativeRecursionContinuation.state` was already non-Clone. Adding a
manual `Drop` forbids partial moves out of the struct; verified no site moves a
field out (only `.cont_stack.len()`/`&`/`.chunks_exact` borrows exist).

## Correctness (base == after, byte-identical)

All results identical before/after, across default and burst=64 (many-yield)
regimes:

| workload | result (base == after) |
| --- | --- |
| rec_mutual:mf/1 40 | 102334155 |
| fib:fib/1 37 | 24157817 |
| jit_tailchain:run/1 100000000 | 100000000 |
| BURST=64 rec_mutual:mf/1 32 | 2178309 |
| BURST=64 fib:fib/1 28 | 317811 |
| BURST=64 rec_mutual:mf/1 36 | 14930352 |

Suites (debug, `--features unsafe-jit`): `compile_and_run` 44, `equivalence`
75, `reduction_accounting` 5, `recursion_fairness` 1, plus interp
native/yield/recursion filters -- all pass. `just gate` green (fmt, clippy
-D warnings, check-layers, fixture/trace-oracle).

## Counters (perf stat -r 5, this box)

Box was contended during measurement (load avg ~5.5-8). `instructions:u` is
load-independent and perf reported 0.00% run-to-run variance, so it is the
authoritative signal; `cycles:u` is reported but is NOT trustworthy here (see
the control below).

Default burst (the ship config -- fast-resume is default-off, burst=4096):

| workload | metric | base | after | delta |
| --- | --- | ---: | ---: | ---: |
| mf/1 40 | instructions | 16.368B | 16.377B | +0.06% |
| mf/1 40 | cycles | 3.648B | 3.586B | -1.7% (noise) |
| fib/1 37 | instructions | 3.7694B | 3.7729B | +0.09% |
| fib/1 37 | cycles | 0.9076B | 0.8949B | -1.4% (noise) |
| tailchain 100M | instructions | 2264423504 | 2264422753 | ~0 (CONTROL) |
| tailchain 100M | cycles | 0.5259B | 0.5179B | -1.5% (noise) |

CONTROL-GROUP PROOF the cycles deltas are noise: tailchain is a self-tail loop
with no continuation stack, so this change provably cannot touch it -- and its
instructions ARE byte-identical (2264423504 vs 2264422753 = 751 ins of 2.26B).
Yet its cycles still moved -1.5%, the SAME direction and magnitude as mf/fib.
So the ~1.5% "cycles win" on all three is contended-box variance, not the
change. The deterministic signal (instructions) shows a tiny INCREASE.

Burst=64 (yield-heavy stress; a yield every 64 reductions instead of 4096 --
amplifies the per-yield cost ~64x, mf/1 36, two interleaved passes):

| metric | base | after | delta |
| --- | ---: | ---: | ---: |
| instructions | 33.114B | 33.207B | +0.28% (+93M, deterministic) |
| cycles | 13.69-13.75B | 13.66-13.78B | neutral |
| branches | 5.163B | 5.133B | -0.6% |

+93M instructions over ~10.5M yields ~= +9 instructions per yield: the pool
bookkeeping costs about what the malloc/free it removed cost. No cycles win.

## Profile before/after (perf record dwarf, burst=64 mf/1 36, self-cost)

| symbol | base | after |
| --- | ---: | ---: |
| drop_in_place<NativeRecursionYieldState> | 2.67% | 2.88% |
| libc malloc | 0.90% | 0.11% |
| dreamvm_interp::acquire_cont_buffer | -- | 1.67% |
| libc cfree / __rust_dealloc | ~0.01% | ~0.01% |

Reading: the change did exactly what it was built to do -- `malloc` fell
0.90% -> 0.11% (the `to_vec` alloc is gone; the residual 0.11% is other Vec
churn). But `acquire_cont_buffer` appeared at 1.67%, MORE than the malloc it
replaced, so the trade is a net loss. And the row the study targeted --
`drop_in_place<NativeRecursionYieldState>` -- did NOT shrink (2.67% -> 2.88%).

## Where the cost actually is (the real lever, for the next lane)

The `drop_in_place<NativeRecursionYieldState>` row is NOT the Vec free: the
free (`cfree`/`__rust_dealloc`) is ~0.01% in both builds. The 2.67-2.88% is the
`sites: Arc<[NativeRecursionSite]>` atomic refcount decrement -- an interlocked
RMW that costs disproportionately under contention. Every yield does
`Arc::clone(native_sites)` at construction (compiler.rs) and every drop
decrements it, for the SAME compiled-function metadata array every time. That
per-yield atomic churn is the cost, and buffer pooling does not touch it.

A future lane that wants the yield-path win should attack the Arc churn, not the
buffer: e.g. do not store the `Arc<[Site]>` in the parked state at all --
re-derive `sites` from the compiled function at resume/materialize time (the
resume path already has `module` + `function`/`arity` and can look the compiled
entry up in the JIT cache). That removes both the per-yield `Arc::clone` and the
per-drop decrement. It is out of R1's "buffer pooling" scope and touches the
resume/materialize signatures + cache, so it needs its own lane. The scheduler
round-trip (`run_one_with_same_process_continuation` 36% of the burst=64
profile) remains the dominant yield-boundary cost and is R2's target.

## Verdict

DO NOT LAND. Neutral-to-negative: instructions flat-to-+0.28%, no deterministic
cycles win (the apparent win is contended-box noise, disproven by the tailchain
control). The buffers are small (recursion depth, tens of words), so the
malloc/free removed is cheap, and the thread-local pool bookkeeping costs the
same. The profile row the mission targeted is Arc-refcount-bound, untouched by
pooling. The mechanism + measurements are preserved on the branch for the
record; the code should be reverted before any integration.

Files touched by the experiment:
- `crates/dreamvm-interp/src/lib.rs` (pool + acquire/release + Drop; removed
  dead `Clone` derive on `NativeRecursionYieldState`).
- `crates/dreamvm-jit-cranelift/src/compiler.rs` (`execute_jit` yield arm).
