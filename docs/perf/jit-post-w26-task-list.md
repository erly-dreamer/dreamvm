# JIT post-W26 perf issues

This is the working issue list from the fresh post-W26 frame-pointer profiles
captured on 2026-07-07. It records the concrete perf problems to work through;
individual landed fixes still get their own run notes under `docs/perf/runs/`.

## Profile facts

- `tailchain` is now almost entirely inside generated code:
  `jit_pong_2_1` 38.61% self and `jit_ping_2_0` 37.32% self. The old
  `shim_store_int` symbol is gone from the visible top profile.
- `mutual` is mixed generated-code plus frame/Y movement cost:
  `jit_mf_1_0` 26.27%, `jit_mg_1_1` 17.67%, `Term::drop` 5.66%,
  `shim_move_x_y` 4.98%, `Term::clone` 3.96%, `shim_deallocate` 2.94%,
  and `shim_allocate` 2.60%.
- `fib` shows the same non-tail recursion shape:
  `jit_fib_1_0` 42.66%, `Term::drop` 5.60%, `shim_move_x_y` 4.43%,
  `Term::clone` 4.22%, `shim_deallocate` 2.47%, `shim_is_integer` 1.82%,
  and `shim_allocate` 1.16%.
- Hardware counters are available on this dev box and are a useful A/B signal
  when wall-time rows are noisy. Use `perf stat -r 5 -e
  task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u` alongside
  hyperfine: wall time remains the user-visible gate, while retired
  instructions, cycles, and branch misses help decide whether a candidate really
  removed work or merely shifted samples inside a busy-host run.

## Issues

- [x] `fib` / `mutual`: `Move X -> Y` still crosses a Rust shim for fixnum
  saved intermediates.
  - Evidence: `shim_move_x_y` is 4.98% self in `mutual` and 4.43% self in
    `fib`; adjacent `Term::clone` / `Term::drop` cost is also visible.
  - Result: generated-code inline attempts regressed, so the landed fix keeps
    the call boundary and fast-paths immediate-over-immediate copies inside
    `shim_move_x_y`.
  - Post-change `fib:fib/1 37`: `Term::drop` fell from 5.60% to 2.33%, and
    `Term::clone` fell from 4.22% to 2.11%.
  - Run note: `docs/perf/runs/jit-shim-move-xy-fastpath-2026-07-07.md`.

- [ ] `fib` / `mutual`: other immediate moves may still pay generic move
  shims after `Move X -> Y` is fixed.
  - Evidence to collect after the first fix: profiles for `Move Y -> X`,
    `Move X -> X`, and literal-to-X/Y move shims.
  - Rejected shape: generated inline `Move X -> Y` with an
    immediate-over-immediate fast path regressed `fib:fib/1 37`
    1.243 s -> 1.281 s and was neutral on `rec_mutual:mf/1 36`
    793.5 ms -> 791.2 ms. Keep the current shim-local fast path unless a
    different generated shape has fresh evidence.
  - Rejected adjacent shape: an inline small-integer fast path for
    `is_integer` regressed `fib:fib/1 37` 1.236 s -> 1.307 s and
    `rec_mutual:mf/1 36` 792.8 ms -> 808.3 ms. The visible shim self-time did
    not translate to a wall-time win.
  - Partial result: the shim-local `is_integer` small-int fast path kept the
    call boundary and avoided `Term::view()` for small integers. `fib:fib/1 37`
    improved 1.241 s -> 1.214 s in the focused A/B; `rec_mutual:mf/1 36` and
    `tailchain` were neutral. In the `fib` profile, `tagged::view` moved
    3.51% -> 0.29% and `shim_is_integer` moved 1.83% -> 1.13%.
  - Run note: `docs/perf/runs/jit-is-integer-shim-fastpath-2026-07-07.md`.
  - Next move if still hot: extend the same immediate-safe codegen pattern.

- [ ] `fib` / `mutual`: fixed-frame allocate/deallocate still shows up in
  non-tail recursion.
  - Evidence: `shim_deallocate` is 2.94% self in `mutual` and 2.47% self in
    `fib`; `shim_allocate` is 2.60% self in `mutual` and 1.16% self in `fib`.
  - Partial result: shim-local frame cleanup keeps the call boundary but removes
    redundant nil writes on allocate and skips destructor work for immediate
    terms on deallocate. `fib:fib/1 37` improved 1.239 s -> 1.193 s in the
    focused A/B, while `rec_mutual:mf/1 36` and `tailchain` were neutral.
    `rec_mutual:mf/1 36` profile moved `shim_deallocate` 3.02% -> 1.95% and
    `shim_allocate` 2.11% -> 0.82%.
  - Run note: `docs/perf/runs/jit-frame-shim-fastpath-2026-07-07.md`.
  - Rejected shape: generated inline allocate/deallocate paths regressed
    `fib:fib/1 35`; allocate-only still lost roughly 6%.
  - Next move: only revisit with a different shape, not unrolled generated
    frame code.
  - Guardrail: preserve unwind, Y-root, slab-full, and collector-facing
    behavior.

- [x] `tailchain`: cross-member `CallOnly` still used a native call plus
  return between SCC members.
  - Evidence: after guarded-X caching, `jit_tailchain:run/1 300000000` still
    spent 40.86% in `jit_ping_2_0` and 38.84% in `jit_pong_2_1`; the generated
    bodies still included a real native call/return at every member edge.
  - Result: admitted multi-function tail cycles now compile hidden Cranelift
    `tail`-ABI bodies behind normal-ABI wrappers. Recursion-mode member
    `CallOnly` lowers to `return_call`, discarding the current native frame on
    every ping/pong hop.
  - Cost paid: Cranelift x86_64 requires `preserve_frame_pointers=true` for
    `return_call`; A/B checks found `fib` and `rec_mutual` neutral within noise.
  - Post-change `jit_tailchain:run/1 100000000`: 929.9 ms -> 436.4 ms,
    `tail` 2.13x +/- 0.10 faster than the previous tail-cycle cache build.
  - Run note: `docs/perf/runs/jit-tailcycle-return-call-2026-07-07.md`.

- [ ] `tailchain`: generated ping/pong bodies still dominate after the member
  edge starts using `return_call`.
  - Evidence: `jit_pong_2_1` is 38.61% self and `jit_ping_2_0` is 37.32%
    self; the old store shim is gone from the visible top profile.
  - Done in this pass: burst sweep confirmed the default 4096 is already best
    within noise, and guarded-X operand caching for multi-function tail cycles
    delivered a 1.04x +/- 0.03 `tailchain` win without keeping the broad fib
    regression.
  - Follow-up: the return-call pass cut wall time by about half, but the fresh
    profile still shows `jit_pong_2_tail_2` at 29.70% and `jit_ping_2_tail_0`
    at 27.27%.
  - Partial result: a narrow fused two-member lowered-label tail-cycle path
    compiles both member bodies into one generated function per public entry.
    Member `CallOnly` keeps the existing budget-spent unwind check, then jumps
    to the target member label with raw accumulator block parameters on the
    non-spent edge. `jit_tailchain:run/1 100000000` improved
    431.0 ms -> 398.5 ms, about 1.08x +/- 0.04, while `fib:fib/1 37` and
    `rec_mutual:mf/1 36` were neutral.
  - Run notes:
    `docs/perf/runs/jit-tailcycle-lattice-cache-2026-07-07.md`,
    `docs/perf/runs/jit-tailcycle-return-call-2026-07-07.md`,
    `docs/perf/runs/jit-tailcycle-fused-loop-2026-07-07.md`.
  - Remaining next move: full raw accumulator propagation across SCC tail-call
    members for the broader tail-cycle shapes. Keep the broad cases on the
    existing hidden-body `return_call` path until their label and block-shape
    constraints are modeled explicitly.
  - Rejected shape: a narrow raw-arg path for hidden tail-cycle bodies was
    correct under the focused JIT tests after tightening heap-accumulator
    admission, but it was a catastrophic perf loss. `jit_tailchain:run/1`
    at 1000000 slowed from 26 ms to 2.515 s, and 10000000 timed out at 10 s.
    Do not resume that ABI shape without first inspecting the generated code
    and proving it does not fall back through the interpreter or a bad tail-call
    convention.
  - Rejected shape: moving fused-loop accumulator X stores to the cold
    budget-spent edge preserved focused correctness tests, but made the hot path
    pathological. A `jit_tailchain:run/1 100000000` A/B did not complete the
    candidate row in a reasonable window after current tip measured 400.1 ms;
    a 1000000-step smoke returned correctly but took 1.89 s. Keep the current
    hot-edge store until the generated code is inspected and the block-argument
    shape is understood.
  - Rejected shape: relaxing fused-tail admission from exactly two members to
    any same-arity N-member cycle passed the existing 2-member, 3-member, and
    heap-in-tail-cycle focused tests, but did not improve the measured
    three-member cycle. A temporary OTP-compiled `jit_tailcycle3:run/1
    100000000` row moved 423.8 ms -> 429.7 ms, while the existing 2-member
    `jit_tailchain:run/1 100000000` guardrail stayed flat at 395.3 ms ->
    395.0 ms. Keep the 2-member gate until generated code inspection explains
    how to avoid duplicating too much member-body cost.
  - Candidate shape: broaden the fused raw-block-parameter loop once the
    broader SCC label model is explicit.

- [ ] `fib` / `mutual`: recursive native calls still return through boxed X0
  semantics.
  - Evidence: JIT bodies dominate, but clone/drop and frame movement remain
    visible around recursive call boundaries.
  - Rejected shape: internal recursion bodies returning a packed raw-result word
    (tagged fixnum for OK fixnum, zero for OK non-fixnum, status code for
    non-OK), with public wrappers decoding tagged success back to `JITFRAME_OK`,
    passed the focused compile-and-run suite but regressed `fib:fib/1 37`
    1.145 s -> 1.205 s. `rec_mutual:mf/1 36` stayed neutral at 788.2 ms ->
    791.3 ms, and `jit_tailchain:run/1 100000000` stayed neutral at
    396.0 ms -> 397.7 ms. Do not resume this return-packing shape without a
    generated-code inspection that shows the added return decode and wrapper
    branch are gone from the hot path.
  - Rejected shape: caching raw Y-register facts for recursion-mode fixnum
    arithmetic, while still writing boxed Y slots for unwind/GC coherence,
    passed the focused unsafe-JIT compile-and-run suite, tail-cycle equivalence,
    and tailchain activation checks. Wall time did not improve:
    `fib:fib/1 37` moved 1.174 s -> 1.203 s, `rec_mutual:mf/1 36` stayed flat
    at 796.1 ms -> 793.3 ms, and `jit_tailchain:run/1 100000000` moved
    394.8 ms -> 401.2 ms. The call-stack profile explains why: on `fib`,
    `shim_move_x_y` stayed flat at 4.30% -> 4.32%, while generated-body self
    time grew `jit_fib_1_0` 42.42% -> 50.00%. Hardware counters agreed:
    retired instructions were essentially unchanged, about 23.212B both ways,
    while cycles grew 5.723B -> 6.043B. Do not resume this raw-Y fact-cache
    shape without first proving it removes actual shim calls or reduces generated
    body cycles.
  - Next move: investigate a raw return-value ABI for recursion-mode member
    calls when the value is proven fixnum.
  - Fallback: keep exception, unwind, and bignum promotion paths on the existing
    boxed path.

- [ ] Reprofile the compute rows after each fix.
  - Confirm whether `shim_move_x_y`, `Term::clone`, and `Term::drop` move down.
  - Confirm whether `tailchain` remains pure generated-body cost.
  - Use the fresh profile, not the old suspected symbol list, to pick the next
    issue.
  - Burst sweep on the current return-call tip was neutral: `fib:fib/1 37`
    4096 1.240 s, 8192 1.238 s, 16384 1.248 s; `rec_mutual:mf/1 36` 4096
    795.0 ms, 8192 794.2 ms; `jit_tailchain:run/1 100000000` 4096 430.2 ms,
    8192 431.8 ms. Keep the default at 4096.
  - Rejected shape: collapsing `JitCache` probes into a single precomputed
    `CacheKey` lookup for `run_or_interpret` and `CraneliftLeafJit::try_call`
    passed the focused unsafe-JIT compile-and-run suite, tail-cycle
    equivalence, and tailchain activation checks, but wall time stayed flat.
    Against `/tmp/dreamvm-current-tip`, `fib:fib/1 37` moved 1.168 s ->
    1.151 s inside noise, `rec_mutual:mf/1 36` moved 793.8 ms -> 797.3 ms,
    and `jit_tailchain:run/1 100000000` moved 396.1 ms -> 396.3 ms. Do not
    prioritize cache probe cleanup until a fresh profile shows cache lookup rows
    above generated-body and frame costs.
  - Rejected shape: aggregating reduction charges across straight-line emitted
    blocks, while flushing before labels, branches, budget checks, returns, and
    unwinds, passed compile-and-run, reduction-accounting, tail-cycle
    equivalence, and tailchain activation tests. Wall time did not clearly move:
    `fib:fib/1 37` moved 1.185 s -> 1.159 s inside noise,
    `rec_mutual:mf/1 36` stayed flat at 786.8 ms -> 786.5 ms, and
    `jit_tailchain:run/1 100000000` stayed flat at 399.7 ms -> 394.8 ms.
    Hardware counters did not show removed work. On `fib`, retired
    instructions rose 23.2114B -> 23.2141B and branches rose 4.0216B ->
    4.0221B. On `rec_mutual`, retired instructions rose 13.9458B -> 13.9482B
    and branches rose 2.3696B -> 2.3704B. Do not resume this charge aggregation
    shape unless the generated code shows fewer `fcalls` memory operations
    without increasing branch/body instruction count.

- [ ] `call_ext`: do not resume without fresh evidence.
  - Current state: the static `erlang:++/2` path has already been cut to a much
    smaller row.
  - Trigger to reopen: a fresh post-JIT profile puts `call_ext` back above the
    compute rows.

- [ ] Scheduler pending-work scans: keep parked until JIT compute rows are
  worked down further.
  - Current state: a counter/index may still help `ring`, but it needs a
    mutation-site audit.
  - Trigger to reopen: compute rows stop dominating the perf queue, or a fresh
    `ring` profile shows the scans back on top.
