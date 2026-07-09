# JIT post-W26 perf issues

> **STATUS (2026-07-10): mostly landed; superseded as a working list.**
> The 2026-07-09 structural pass replaced this list's premises: current
> analysis lives in `ideal/` (actual-vs-ideal budgets), the current
> queue in `docs/process/backlog.md` ("the scheduler-seam program"),
> and the re-baselined numbers in `status.md`. The one still-live item
> here -- "process-op JIT or process-slot context join" -- has its
> SUBSTRATE landed (CurrentProcessSlot, runs/current-process-slot-
> 2026-07-09.md); the remaining unchecked micro-items (immediate-move
> generic cost, allocate/deallocate rows) are absorbed into
> `ideal/recursion-rows.md` items 5/1. Retained for archaeology.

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

- [ ] `fib` / `mutual`: fused non-tail recursion still stores suspended
  activations in the boxed Y stack.
  - Fresh post-continuation profile result: `fib:fib/1 37` is now 972.8 ms
    with 4.9115B cycles and 22.2000B instructions; `rec_mutual:mf/1 36` is
    620.1 ms with 3.1051B cycles and 13.4271B instructions. The top symbols
    are no longer recursive native-call status checks, but generated bodies
    plus boxed-frame traffic.
  - Flat profile: `fib` has `jit_fib_1_fusedcall_0` 28.57%,
    `shim_move_x_y` 7.07%, `Term::drop` 4.08%, `shim_deallocate` 3.45%,
    `Term::clone` 2.40%, and `shim_is_integer` 2.40%. `mutual` has
    `jit_mf_1_fusedbody_0` 36.86%, `shim_move_x_y` 6.96%,
    `shim_deallocate` 4.49%, `Term::drop` 3.68%, `Term::clone` 2.74%, and
    `shim_is_integer` 2.26%.
  - Interpretation: explicit continuations removed the native recursive call,
    but each suspended BEAM activation still pays boxed Y-frame semantics for
    values that are immediate on these rows. A typed continuation-payload stack
    for admitted immediate/fixnum recursion shapes could push the continuation
    ID plus saved immediate Y values together, bypassing `Allocate`,
    `Move X -> Y`, `Deallocate`, and most `Term` clone/drop work on the hot
    path. Cold unwind would re-box those payloads into `UnwoundFrame`s.
  - Guardrail: reject or fall back for any member whose Y payload may contain a
    heap term, and keep the current boxed path for exception, bignum promotion,
    GC-visible Y frames, and shape misses. The existing heap-in-Y recursion
    tests are the backstop.
  - Partial result: fused non-tail recursion now has a generated immediate
    Y-frame path for `Allocate 1`, `Move X -> Y`, and `Deallocate 1`. It keeps
    the real Y stack as the unwind source, but bypasses the hot Rust shims when
    the saved slot is immediate. Heap and bignum cases fall back to the existing
    boxed path.
  - Post-change timing: `fib:fib/1 37` moved 972.8 ms -> 930.3 ms,
    `rec_mutual:mf/1 36` moved 620.1 ms -> 546.2 ms, and
    `jit_tailchain:run/1 100000000` stayed neutral at 392.9 ms -> 397.2 ms.
    Hardware counters show the real work reduction: `fib` instructions fell
    22.2000B -> 19.3313B and `rec_mutual` instructions fell 13.4271B ->
    11.6543B.
  - Post-change flat profiles no longer show `shim_move_x_y` or
    `shim_deallocate` in the visible top set for either `fib` or `rec_mutual`.
    The remaining rows are generated fused-body code, scheduler/seam/cache
    overhead, `shim_is_integer`, and unwind spill machinery.
  - Remaining shape: a full typed continuation-payload stack would still remove
    the boxed Y slab as the suspended-activation store, but it must now beat the
    generated immediate Y-frame baseline and carry a cold unwind reboxing design.
  - Follow-up result: fused recursion unwind edges now route through one shared
    cold spill/drain block instead of duplicating `shim_spill_frame` plus
    continuation draining at every miss site. This is mainly a code-layout win:
    `fib` CLIF shrank 44.7KB -> 17.5KB and external calls dropped 82 -> 13;
    the `rec_mutual` shared body shrank 122.8KB -> 35.1KB and external calls
    dropped 260 -> 25. Hardware counters moved modestly but in the right
    direction: `fib` cycles 4.6600B -> 4.5931B and `rec_mutual` cycles
    2.7709B -> 2.7391B.
  - Run notes:
    `docs/perf/runs/jit-post-continuation-reprofile-2026-07-07.md`.
    `docs/perf/runs/jit-inline-immediate-y-frame-2026-07-07.md`.
    `docs/perf/runs/jit-fused-unwind-shared-cold-block-2026-07-07.md`.
    `docs/perf/runs/jit-native-recursion-yield-2026-07-08.md`.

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
  - Landed follow-up: the fused two-member path no longer stores raw
    accumulator values back into `X[0]` and `X[1]` before every member budget
    check. The hot non-spent edge jumps with raw `(N, Acc)` params only; the
    spent block receives those params, reboxes them into X slots, and then uses
    the existing frame-less tail-call unwind path. Internal supported guard
    labels also carry raw params, so clause fallthroughs no longer depend on
    stale X-slot state. `jit_tailchain:run/1 100000000` improved
    360.6 ms -> 275.5 ms, about 1.31x +/- 0.04; counters moved
    1.8191B -> 1.3726B cycles and 9.8484B -> 5.3748B instructions. `fib` was
    counter-neutral and `rec_mutual` was slightly positive.
  - Run notes:
    `docs/perf/runs/jit-tailcycle-lattice-cache-2026-07-07.md`,
    `docs/perf/runs/jit-tailcycle-return-call-2026-07-07.md`,
    `docs/perf/runs/jit-tailcycle-fused-loop-2026-07-07.md`,
    `docs/perf/runs/jit-tailcycle-cold-rebox-2026-07-08.md`.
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
  - Intermediate failure: moving fused-loop accumulator X stores to the cold
    budget-spent edge before internal labels carried raw params preserved
    focused correctness tests, but made the hot path pathological. The
    generated code still reloaded stale X slots after guard-fail branches inside
    a member. The landed cold-rebox pass fixes that by extending the raw
    block-argument shape to supported internal guard labels as well as member
    entry labels.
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

- [x] `fib` / `mutual`: recursive native calls still return through boxed X0
  semantics.
  - Evidence: JIT bodies dominate, and generated-code inspection now pins the
    hottest samples to recursion member-call return/status checks. See
    `docs/perf/runs/jit-generated-code-inspection-2026-07-07.md`.
  - Fresh dump/profile result: `fib:fib/1 37` generated a `0x868` byte body.
    Its hottest generated offsets were `jit_fib_1_0+0x30c` and
    `jit_fib_1_0+0x49b`, immediately after the first and second recursive
    self-calls. `rec_mutual:mf/1 36` showed the same shape at
    `jit_mf_1_0+0x30b`, `jit_mf_1_0+0x49e`, `jit_mg_1_1+0x2a8`, and
    `jit_mg_1_1+0x43c`.
  - Interpretation: member calls still use the public `(frame, ctx) -> status`
    ABI and success values still cross through boxed X/Y-register frame
    semantics. Local OTP inspection showed the BEAM JIT uses ordinary machine
    calls for non-tail local calls, branches for tail calls, and keeps the
    reduction decrement in return/module code. The reference shape avoids a
    public status-return check on every successful local call; it does not point
    at broad non-tail recursive body duplication as the main answer.
  - Rejected shape: internal recursion bodies returning a packed raw-result word
    (tagged fixnum for OK fixnum, zero for OK non-fixnum, status code for
    non-OK), with public wrappers decoding tagged success back to `JITFRAME_OK`,
    passed the focused compile-and-run suite but regressed `fib:fib/1 37`
    1.145 s -> 1.205 s. `rec_mutual:mf/1 36` stayed neutral at 788.2 ms ->
    791.3 ms, and `jit_tailchain:run/1 100000000` stayed neutral at
    396.0 ms -> 397.7 ms. Do not resume this return-packing shape without a
    generated-code inspection that shows the added return decode and wrapper
    branch are gone from the hot path.
  - Rejected shape: internal recursion bodies returning a distinct raw-fixnum
    success word, public status wrappers, and member callers merging raw
    continuations through a Cranelift block parameter passed the focused
    compile-and-run, reduction-accounting, tail-cycle equivalence, and tailchain
    activation checks. It regressed wall time against `/tmp/dreamvm-current-tip`:
    `fib:fib/1 37` 1.134 s -> 1.300 s, `rec_mutual:mf/1 36` 791.0 ms ->
    812.3 ms. `jit_tailchain:run/1 100000000` stayed inside noise at
    398.1 ms -> 391.2 ms. Do not resume raw-success member returns unless the
    generated code removes the per-edge wrapper, branch, and X0 store.
  - Rejected shape: hidden non-tail recursion bodies using Cranelift's `Winch`
    calling convention behind public SystemV wrappers passed the same focused
    correctness checks, but did not improve the affected rows:
    `fib:fib/1 37` 1.177 s -> 1.261 s, `rec_mutual:mf/1 36` 780.6 ms ->
    783.8 ms, and `jit_tailchain:run/1 100000000` stayed inside noise at
    391.2 ms -> 387.0 ms. Do not resume a call-convention-only member ABI.
  - Rejected shape: one-level same-SCC non-tail member inlining, with callee
    unwinds threaded through the caller propagation block, passed the focused
    compile-and-run, reduction-accounting, tail-cycle equivalence, and tailchain
    activation checks. Wall time regressed:
    `fib:fib/1 37` 1.196 s -> 1.319 s and `rec_mutual:mf/1 36` 791.4 ms ->
    821.1 ms; `jit_tailchain:run/1 100000000` stayed neutral at 395.4 ms ->
    396.8 ms. Hardware counters showed the trap: the candidate retired fewer
    instructions on fib and mutual, but cycles rose. The generated executable
    mapping doubled from `0x1000` to `0x2000` for fib, mf, and mg. Do not resume
    full member-body duplication without a code-layout plan that reduces cycles,
    not only instruction count.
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
  - Landed shape: fused non-tail recursion SCCs now use an explicit
    continuation stack. A member `Call` pushes a compact continuation ID into
    the JIT frame continuation stack and jumps to the callee label. `Return`
    pops and dispatches to the saved continuation; cold unwind drains the same
    stack into `UnwoundFrame`s. This removes the recursive native call and hot
    post-call status branch without duplicating callee bodies at each edge.
  - A/B result: against the diagnostic-only baseline,
    `fib:fib/1 37` improved 1.179 s -> 978.0 ms and
    `rec_mutual:mf/1 36` improved 797.3 ms -> 626.4 ms.
    `jit_tailchain:run/1 100000000` stayed neutral at 407.4 ms -> 388.8 ms.
    Hardware counters agreed: fib cycles 5.9546B -> 4.8898B, mutual cycles
    3.9931B -> 3.1385B, tailchain cycles 1.9483B -> 1.9375B. Keep this path.
  - Shared-body follow-up: one-member SCCs keep the direct body, so `fib` stays
    unchanged. Multi-member non-tail SCCs now compile one shared fused body and
    public wrappers that store `JitFrame.entry_label` before entering it. Against
    the per-entry fused-body candidate, `rec_mutual:mf/1 36` stayed neutral to
    slightly better at 621.1 ms -> 617.9 ms; cycles improved 3.1877B ->
    3.1028B and retired instructions improved 13.4847B -> 13.4276B. Dumped
    code now shows one `rec_mutual` shared body at 12288 bytes plus two wrapper
    entries of about 4KB each, instead of one full fused body per public entry.
  - Fallback: keep exception, unwind, and bignum promotion paths on the existing
    boxed path.
  - Native-yield follow-up: budget-spent typed fused recursion now suspends as a
    process-owned native continuation instead of reconstructing boxed
    interpreter frames just to re-enter the same fused region on the next slot.
    The continuation stores logical MFA identity, raw fixnum hot state, raw
    continuation words, target member label, and the pending continuation ID.
    It stores no raw JIT code pointer; resume rechecks the current compiled
    entry, and introspection, exception, code-load, and defensive bail cases
    materialize through the existing boxed unwind path.
  - Native-yield result: focused `fib:fib/1 37` moved 613 ms -> 428 ms median
    from the cache-collapse baseline, and `rec_mutual:mf/1 36` moved
    363 ms -> 252 ms. Hardware counters moved with the wall-time rows:
    `fib` cycles 3.0199B -> 2.0185B and instructions 10.6811B -> 6.8764B;
    `rec_mutual` cycles 1.7844B -> 1.2016B and instructions 6.5874B ->
    4.5155B.
  - Native-yield profile: the old reconstruction path is no longer visible in
    the top rows. `fib` is now `jit_fib_1_fusedcall_0` 45.49%,
    scheduler `run_one` 18.50%, `execute_jit` 1.88%, `run_slot` 1.84%, and
    `resume_native_recursion` 1.26%. `rec_mutual` is
    `jit_mf_1_fusedbody_0` 49.73%, scheduler `run_one` 11.92%,
    `resume_native_recursion` 3.11%, `ProcessTable::get` 1.95%,
    `execute_jit` 1.61%, and `run_slot` 1.37%.
  - Rejected follow-up: packing the typed continuation id and raw payload into
    one native word passed focused correctness checks, but did not improve the
    measured rows. `fib:fib/1 37` stayed neutral at 414 ms -> 413 ms median,
    `rec_mutual:mf/1 36` regressed 256 ms -> 268 ms, and
    `jit_tailchain:run/1 100000000` was noisy-slower at 389 ms -> 402 ms.
    Hardware counters showed why: `rec_mutual` retired instructions rose
    4.5224B -> 4.8148B. Do not resume this packed-continuation-word shape
    unless generated-code inspection proves the pack and unpack work moved cold.
  - Run notes:
    `docs/perf/runs/jit-native-recursion-yield-2026-07-08.md`.
    `docs/perf/runs/jit-packed-continuation-negative-2026-07-08.md`.

- [ ] Reprofile the compute rows after each fix.
  - Confirm whether `shim_move_x_y`, `Term::clone`, and `Term::drop` move down.
  - Confirm whether `tailchain` remains pure generated-body cost.
  - Use the fresh profile, not the old suspected symbol list, to pick the next
    issue.
  - Fresh post-continuation result: `fib` and `mutual` still show boxed
    Y-frame traffic after the recursive edge removal, while `tailchain` remains
    generated-body dominated (`jit_pong_2_fused_1` 27.30% and
    `jit_ping_2_fused_0` 25.31%) with scheduler overhead next. The next
    implementation should target typed continuation payloads for non-tail
    recursion before returning to tailchain raw-accumulator experiments.
  - Burst sweep on the current return-call tip was neutral: `fib:fib/1 37`
    4096 1.240 s, 8192 1.238 s, 16384 1.248 s; `rec_mutual:mf/1 36` 4096
    795.0 ms, 8192 794.2 ms; `jit_tailchain:run/1 100000000` 4096 430.2 ms,
    8192 431.8 ms. Keep the default at 4096.
  - Superseded rejection: collapsing `JitCache` probes into a single
    precomputed `CacheKey` lookup was neutral before typed hot state and
    hot-frame SSA, because generated-body and boxed-frame costs dominated. The
    shape became valuable once those blockers moved down.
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
  - Landed shape: fused non-tail recursion now has typed hot state for admitted
    arity-1 fixnum SCCs. Member labels, local branch labels, and continuation
    blocks carry raw `X0` plus raw `Y0` where needed; boxed X/Y state is
    materialized only at final return, budget unwind, bignum/shape miss, or
    interpreter boundary. The live-hook regression that caught stale boxed X
    reloads is pinned by `recursion_live`.
  - Fresh profile after typed hot state: `fib(35)` in `perf-throughput.sh`
    improved to 289.50 ms compute and 5.88x vs OTP; focused raw wall time is
    318 ms median, down from the prior store-int artifact's 526 ms. `fib(37)`
    moved from the post-continuation 978 ms class to 783 ms, with cycles
    4.8898B -> 3.9193B. `rec_mutual:mf(32)` moved 144 ms -> 113 ms in the
    focused raw wall check. The deeper `rec_mutual:mf(36)` row stayed neutral
    on wall time at about 615 ms, but retired instructions fell from the
    13.4276B class to 7.3351B, while cycles stayed near 3.1B. That says typed
    state removed boxed work, and the remaining mutual bottleneck is now branch
    layout, code size, or continuation dispatch rather than X/Y boxing.
  - Next target from the fresh evidence: keep working inside the fused generated
    body. For `fib`, reduce reduction-counter memory traffic and continuation
    stack traffic without weakening exact reduction accounting. For
    `rec_mutual`, inspect branch layout and shared-body dispatch because the
    instruction count moved but cycles did not. Keep tailchain parked unless a
    fresh profile puts it back above the recursion rows.
  - Landed follow-up: typed fused recursion now carries `fcalls` and
    continuation-stack length as raw SSA values through member labels,
    continuations, returns, and budget-unwind blocks. The frame is written back
    only at final return and before cold unwind draining. This keeps exact
    reduction accounting while removing hot frame-budget load/store traffic.
  - Fresh profile after hot-frame SSA: `fib:fib/1 37` moved 783 ms -> 673 ms
    and cycles 3.9193B -> 3.2804B. `rec_mutual:mf/1 36` moved 615 ms ->
    404 ms and cycles 3.0931B -> 1.9317B. The status-table rows now show
    `fib(35)` at 244.63 ms compute / 4.98x vs OTP and `rec_mutual:mf(32)` at
    60.32 ms compute / 5.41x vs OTP. CLIF inspection shows `fcalls` references
    down from 40 to 4 in `fib` and 82 to 6 in the mutual shared body.
  - Rejected follow-up: typed continuation ID dispatch as a guarded Cranelift
    `br_table` replaced the fib two-way compare chain and the mutual four-way
    compare chain, but raised retired instructions and did not improve cycles.
    Against the hot-frame SSA baseline, the candidate measured `fib:fib/1 37`
    at 658 ms with 3.2938B cycles and 11.8140B instructions, and
    `rec_mutual:mf/1 36` at 405 ms with 1.9942B cycles and 7.1654B
    instructions. Keep the linear compare dispatch for now.
  - Landed follow-up: cache lookups on local JIT entry and same-SCC recursive
    entry collapsed to one precomputed `CacheKey` per probe. This moved the
    status-table rows before native yield to `fib` 4.49x and `mutual` 4.40x,
    with focused `fib(37)` at 3.0199B cycles and `rec_mutual:mf(36)` at
    1.7844B cycles.
  - Landed follow-up: native recursion yield/resume removes the boxed
    unwind/re-enter seam on budget-spent typed fused recursion. The fresh
    status-table rows are `fib` 2.75x, `mutual` 2.99x, `tailchain` 3.48x,
    `callext` 6.50x, and `callext_bif` 4.33x. The profile has moved the next
    useful recursion target into generated control flow and the scheduler slot
    boundary. For `rec_mutual`, the direct resume seam is still larger than
    `fib` and deserves inspection, but it is now a smaller target than the
    generated fused body itself.
  - Landed follow-up: the live JIT hook now resolves cache state with one
    `JitCacheLookup` over a precomputed MFA key. The compiled hot path no
    longer pays separate `is_interpreter_only`, `is_known`, and `get_compiled`
    hash probes before every native entry.
  - Fresh profile after cache lookup collapse: `fib:fib/1 37` moved 673 ms ->
    613 ms and cycles 3.2804B -> 3.0199B. `rec_mutual:mf/1 36` moved 404 ms ->
    363 ms and cycles 1.9317B -> 1.7844B. The status-table rows now show
    `fib(35)` at 224.75 ms compute / 4.49x vs OTP and `rec_mutual:mf(32)` at
    48.51 ms compute / 4.40x vs OTP. The remaining `JitCache::lookup` sample is
    only 0.28% in fib and 0.59% in mutual.
  - Run note:
    `docs/perf/runs/jit-cache-lookup-collapse-2026-07-08.md`.
  - Next target from the cache-collapse evidence: the broad native-entry and
    scheduler seam, not another isolated cache probe. `try_call`,
    `try_jit_local_leaf`, `run_slot`, and scheduler accounting together now
    outweigh any individual cache lookup row. The likely high-impact shape is a
    faster recursion resume path that avoids reconstructing to a normal BEAM
    call only to immediately ask the JIT hook for the same compiled recursion
    region on the next slot.
  - Current-tip profile after native recursion yield and before the scheduler
    gate put scheduler `run_one` back as the shared second row: `fib` had
    generated body 49.20% and `run_one` 18.94%; `rec_mutual` had generated
    body 47.34% and `run_one` 13.77%; `tailchain` split generated bodies at
    29.93% / 29.65% with `run_one` 13.69%.
  - Landed follow-up: default-disabled system-monitor hooks now use parsed
    per-VM feature bits before taking the monitor snapshot lock, and dispatch
    slot timing is skipped unless msacc, scheduler wall time, or
    `long_schedule` monitoring is active. This also prevents a monitor armed
    only for another option from acting like `long_schedule` threshold `0`.
  - Scheduler-gate result: `fib:fib/1 37` moved 410 ms -> 399 ms median,
    `rec_mutual:mf/1 36` moved 257 ms -> 244 ms, and
    `jit_tailchain:run/1 100000000` moved 397 ms -> 390 ms. Counters moved
    with wall time: fib cycles 2.0185B -> 1.9571B, mutual cycles 1.2095B ->
    1.1769B, and tailchain cycles 1.9312B -> 1.8833B.
  - Profile check after the scheduler gate: `get_system_monitor_snapshot_on` is
    gone from the visible `fib` top profile, and scheduler `run_one` is down to
    14.51%. Remaining slot-boundary work is registry/thread-local setup,
    default drains, and other clocks.
  - Run note:
    `docs/perf/runs/scheduler-observability-gate-2026-07-08.md`.
  - Landed follow-up: default-empty scheduler diagnostics and drains now use
    explicit hot gates. `DREAMVM_GC_LEAK_POISON` reads reuse the cached term
    gate; socket delivery, inet async completions, OS signals, and port
    owner-delivery messages keep relaxed pending counts; the scheduler skips
    port and OS-signal drain calls when their pending counts are zero.
  - Default-empty-drain result: `fib:fib/1 37` moved 399 ms -> 387 ms median,
    `rec_mutual:mf/1 36` moved 240 ms -> 234 ms, and
    `jit_tailchain:run/1 100000000` moved 379 ms -> 372 ms. Counters moved with
    wall time: fib cycles 1.9778B -> 1.9024B, mutual cycles 1.1743B -> 1.1530B,
    and tailchain cycles 1.8925B -> 1.8551B.
  - Profile check after the empty-drain gates: `getenv` / `CStr`,
    `PortTable::drain_port_messages`, and `os_signal_inbox::drain` are gone
    from the visible tailchain top rows. `SocketDeliveryRegistry::drain_where`
    is down to 0.17%, and `InetAsyncInbox::drain_where` is down to 0.10%.
    Remaining slot-boundary work is generated-code handoff, scheduler
    `run_one`, thread-local registry setup and cleanup, dist/cross-scheduler
    drains, and clocks.
  - Run note:
    `docs/perf/runs/scheduler-default-empty-drain-gates-2026-07-08.md`.
  - Landed follow-up: slot-local context snapshots now use per-scheduler
    generation caches for the module dispatch table and `init_args`; the
    entry-side Running transition, signal-cap check, and trace/save-calls cache
    sync share one `ProcessTable` borrow; the dequeue path avoids a duplicate
    task lookup; and the dist inbox has an empty fast path.
  - Slot-context result: against the post-drain baseline, `fib:fib/1 37`
    moved 1.9024B -> 1.8679B cycles and 6.6346B -> 6.6059B instructions,
    `rec_mutual:mf/1 36` moved 1.1530B -> 1.1198B cycles and 4.3654B ->
    4.3515B instructions, and `jit_tailchain:run/1 100000000` moved 1.8551B
    -> 1.8234B cycles and 9.8720B -> 9.8481B instructions.
  - Profile check after slot-context caching: `DistInboxReceiver::drain` is
    gone from the visible tailchain top rows and `ProcessTable::get` is down to
    0.34% in that sample. Remaining slot-boundary work is thread-local/current
    context publication, cross-scheduler empty drain, GC root setup, and the
    generated-code handoff.
  - Run note:
    `docs/perf/runs/scheduler-slot-context-cache-2026-07-08.md`.

- [x] `call_ext`: remove immediate move ownership traffic from the boxed
  boundary.
  - Fresh evidence after native recursion yield put user-module `CallExt` back
    above the recursion rows. `jit_callext_a:run/2 5M` was 6.50x vs OTP in the
    status table, and the profile had `shim_move_x_x` at 16.34%, `Term::clone`
    at 13.72%, and `Term::drop` at 10.98%.
  - Landed follow-up: `X -> X`, literal -> `X`, literal -> `Y`, and `Y -> X`
    now write immediate tagged words directly when both source and destination
    are immediates, while heap terms stay on normal clone/drop assignment.
  - Result: interleaved release A/B moved `jit_callext_a:run/2 5M` median
    193 ms -> 132 ms. Hardware counters moved cycles 0.922B -> 0.601B and
    instructions 3.046B -> 2.771B. `callext_bif_loop:run/2` was neutral.
  - Run note:
    `docs/perf/runs/jit-immediate-move-shims-2026-07-08.md`.

- [x] `call_ext`: carry typed raw hot state across admitted simple callees.
  - Previous state: after immediate move cleanup, `jit_callext_a:run/2` still
    spent visible time in generated caller/callee bodies, `shim_move_x_x`,
    `shim_is_integer`, `shim_move_x_y`, clone/drop, and the epoch guard.
  - Landed follow-up: compiled ext-call targets now expose an internal summary
    for simple fixnum leaf callees. The caller keeps loop X/Y state as raw SSA
    values across the `CallExt`, executes the callee arithmetic inline after
    the epoch guard, and reboxes only on guard miss, overflow, reload, yield
    coherence, or final external visibility. Branch labels inside the admitted
    self-tail loop also carry raw X block parameters so the base-case fail edge
    does not collapse back to boxed frame state.
  - Result: interleaved release A/B moved `jit_callext_a:run/2 5M` median
    129 ms -> 65 ms against the immediate-move baseline. Hardware counters
    moved cycles 0.603B -> 0.263B, instructions 2.771B -> 1.020B, and branches
    0.567B -> 0.173B. The `callext_bif_loop:run/2` control row was neutral.
  - Dump check: the hot path branches to `block4(v5, v6)`, runs the raw
    cross-module add as `iadd.i64`, has no X1021 scratch swap sequence, and no
    hot `move_y_x` restore.
  - Run note:
    `docs/perf/runs/jit-raw-callext-hot-state-2026-07-08.md`.

- [x] static-BIF `CallExt`: collapse the `Acc ++ []` append setup.
  - Previous state: after raw user-module `CallExt` hot state,
    `callext_bif_loop:run/2 5M` still retired about 3.07B instructions and
    0.647B branches. The profile was dominated by boxed register traffic around
    the static `erlang:++/2` call: tag viewing, clone/drop, `move_x_x`,
    `move_y_x`, allocation, literal moves, generic append dispatch, and integer
    guards.
  - Landed follow-up: the JIT recognizes the exact `move Xsrc -> X0`, `move []
    -> X1`, static `erlang:++/2`, `move X0 -> Xsrc` window when the following
    instruction immediately restores `X0` from Y state. The new shim validates
    `Xsrc ++ []`, charges the append walk cost, leaves the source unchanged on
    the keep-left result, and deopts to the canonical interpreter path on
    failure.
  - Result: interleaved release A/B moved `callext_bif_loop:run/2 5M` median
    169 ms -> 119 ms against the raw `CallExt` baseline. Hardware counters
    moved cycles 0.748B -> 0.557B, instructions 3.072B -> 2.451B, and branches
    0.647B -> 0.477B. The user-module `jit_callext_a:run/2` control row stayed
    retired-work neutral.
  - Run note:
    `docs/perf/runs/jit-static-append-nil-peephole-2026-07-08.md`.

- [x] static-BIF `CallExt`: cache source-invariant nil-RHS append validation.
  - Previous state: after append setup collapse, fresh profile showed the actual
    `Acc ++ []` validation walk on top. The setup was gone, but
    `append_lists_metered_borrowed`, tag viewing, and direct append dispatch
    still walked the unchanged accumulator every iteration to validate the left
    operand and compute raw append cost.
  - Landed follow-up: `JitFrame` now has a small nil-RHS append cache. The
    compiler emits the cached shim only when a static scan proves the source X
    register has no writes outside the skipped append window. The first miss
    validates `Xsrc ++ []` and records the raw `Term` word plus raw append cost;
    later hits charge the cached raw cost without walking the list.
  - Result: interleaved release A/B moved `callext_bif_loop:run/2 5M` median
    131 ms -> 82 ms against the append-peephole baseline. Hardware counters
    moved cycles 0.569B -> 0.342B, instructions 2.451B -> 1.534B, and branches
    0.477B -> 0.302B. The user-module `jit_callext_a:run/2` control row stayed
    retired-work neutral.
  - Fresh profile: the append walk is gone from the top rows. Generated
    `jit_run_2_0` is now the dominant row, followed by scheduler `run_one`,
    `shim_deallocate`, `shim_move_y_x`, `Term::clone`, `shim_move_x_y`, and the
    cached append shim.
  - Run note:
    `docs/perf/runs/jit-static-append-nil-cache-2026-07-08.md`.

- [x] static-BIF `CallExt`: elide the now-unneeded save/restore frame.
  - Previous state: after nil-RHS append caching, `callext_bif_loop` still had
    `allocate 1`, `move X0 -> Y0`, `move Y0 -> X0`, and `deallocate 1` around
    the append site. That frame protected `X0` from the original `call_ext`
    clobber, but the cached native append path no longer clobbers `X0`.
  - Landed follow-up: the JIT recognizes the exact self-tail append frame and
    emits a single aggregate reduction charge plus the cached append-validation
    shim before the existing self-tail backedge. The matcher requires the
    following `call_only` to be the current self-tail loop target.
  - Result: interleaved release A/B moved `callext_bif_loop:run/2 5M` median
    77 ms -> 63 ms against the cached-append baseline. Hardware counters moved
    cycles 0.341B -> 0.264B, instructions 1.534B -> 0.889B, and branches
    0.302B -> 0.197B. The user-module `jit_callext_a:run/2` control row stayed
    retired-work neutral.
  - Fresh profile: the allocate, move X-to-Y, move Y-to-X, and deallocate shims
    are gone from the hot rows. The remaining static-BIF row is generated loop
    code, scheduler seam, result clone/drop visibility, and the cached append
    shim.
  - Run note:
    `docs/perf/runs/jit-static-append-frame-elision-2026-07-08.md`.

- [x] Native recursion seam: share continuation metadata and inline hot saved
  args.
  - Previous state: after fused tail-cycle cold reboxing, the fresh profiles put
    generated JIT bodies first, scheduler `run_one` second, and the native JIT
    entry/resume seam still visible. `fib` had `resume_native_recursion` at
    2.85% and `execute_jit` at 2.55%; `rec_mutual` had `execute_jit` at 4.57%
    and `resume_native_recursion` at 1.70%; `tailchain` had `try_call` at
    3.60% and `execute_jit` at 2.51%.
  - Landed follow-up: typed native-recursion continuation metadata is now
    shared as `Arc<[NativeRecursionSite]>`; resume reuses the parked state's
    metadata; non-yielding calls do not pass metadata; and saved JIT entry args
    use inline `SmallVec<[Term; 4]>` storage for hot arities.
  - Result: hardware counters moved slightly but consistently. Against the
    post-cold-rebox baseline, `fib:fib/1 37` cycles moved 1.8716B -> 1.8521B,
    `rec_mutual:mf/1 36` moved 1.1205B -> 1.1089B, and
    `jit_tailchain:run/1 100000000` moved 1.3727B -> 1.3551B.
  - Interpretation: keep the change, but do not keep drilling this seam as the
    main lever. The fresh profiles still put generated bodies first and
    scheduler `run_one` second. Next target should be generated-body control
    flow for fused recursion or another scheduler slot-boundary collapse if
    fresh profiles keep `run_one` above roughly 15%.
  - Run note:
    `docs/perf/runs/jit-native-recursion-seam-state-2026-07-08.md`.

- [x] Fused recursion cold exits: outline typed reboxing and raw-tail unwind.
  - Previous state: after native recursion seam state sharing, generated fused
    bodies were still the first profile row and carried duplicated cold-exit
    materialization in the CLIF. The hot rows were no longer blocked by boxed
    frame state on every recursive edge, but cold budget and miss exits still
    enlarged the generated bodies.
  - Landed follow-up: typed-current reboxing and arity-1/arity-2 raw-tail
    budget unwinds now go through cold shims. Generated code keeps the hot
    typed state path, writes live `fcalls` and continuation length before the
    cold shim, then jumps to the shared continuation drain. Raw tail-cycle
    exits rebox raw args only at the cold budget-spent boundary.
  - Result: generated shape moved materially. `fib` CLIF dropped 16377 ->
    11750 bytes, the `rec_mutual` shared body dropped 31237 -> 21782 CLIF
    bytes and 8192 -> 4096 mapped bytes, and tailchain ping/pong CLIF dropped
    about 16%. Hardware counters against the native recursion seam baseline
    moved `fib:fib/1 37` cycles 1.8521B -> 1.8022B and instructions 6.5436B
    -> 6.4620B; `rec_mutual:mf/1 36` stayed cycle-neutral but instructions
    fell 4.3020B -> 4.2214B; tailchain stayed cycle-neutral while
    instructions fell 5.3537B -> 5.2008B.
  - Interpretation: keep the change, but do not make the next step another
    cold-exit cleanup. Current profiles still put generated fused bodies first
    and scheduler `run_one` second. Use fresh profiles to choose between
    reducing remaining generated-body control-flow cost and attacking the
    scheduler handoff if `run_one` remains above roughly 15%.
  - Run note:
    `docs/perf/runs/jit-fused-cold-exit-outliner-2026-07-08.md`.

- [x] Typed fused recursion budget aggregation.
  - Previous state: after cold-exit outlining and slot no-work gates, fresh
    profiles still put generated fused bodies first and scheduler `run_one`
    second. The hot typed state path was raw, but CLIF still carried one
    generated `fcalls` decrement per charged instruction inside hot blocks.
  - Landed follow-up: typed fused recursion now accumulates straight-line
    reduction charges during codegen and flushes the raw budget only at typed
    label edges, fused-call budget checks, spent-budget unwind/native-yield
    edges, and fused return continuation dispatch.
  - Result: focused hardware counters moved materially. `fib:fib/1 37`
    elapsed 350.79 ms -> 273.85 ms, cycles 1.6796B -> 1.3362B, and
    instructions 6.3104B -> 5.6013B. `rec_mutual:mf/1 36` elapsed
    221.26 ms -> 190.69 ms, cycles 1.0341B -> 0.8899B, and instructions
    4.1250B -> 3.7722B. The generated shape matches the mechanism:
    `fib` CLIF `iadd_imm` count dropped 27 -> 13 and `rec_mutual` dropped
    51 -> 24.
  - Status run: the integrated `REPS=11 WARMUP=1` status run stayed
    correctness-clean. `fib` moved 2.37x -> 2.04x and `mutual` moved
    2.53x -> 2.35x against OTP.
  - Run note:
    `docs/perf/runs/jit-typed-fused-budget-aggregation-2026-07-08.md`.

- [x] Raw tail-cycle budget SSA.
  - Previous state: typed fused recursion budget aggregation moved `fib` and
    `mutual`, but `tailchain` still carried hot per-instruction
    `frame.fcalls` traffic. The fused ping/pong CLIF each had 22 budget loads,
    20 budget stores, and 20 `iadd_imm` operations.
  - Landed follow-up: fused raw tail-cycle member labels and raw branch labels
    now carry the hot reduction budget as an `i32` block parameter. The emitter
    accumulates charges during codegen and flushes the budget only at member
    jumps, budget-spent unwind, and final return.
  - Result: focused hardware counters moved materially.
    `jit_tailchain:run/1 100000000` elapsed 271.66 ms -> 176.45 ms, cycles
    1.2831B -> 0.8336B, and instructions 5.0742B -> 3.8560B. `fib` stayed
    neutral and `rec_mutual` stayed cycle-neutral, which is the expected
    guardrail shape.
  - Generated shape: `jit_tailchain` ping CLIF dropped 14276 -> 12487 bytes,
    with `fcalls` loads 22 -> 1 and stores 20 -> 4. Pong dropped 14703 ->
    12927 bytes with the same budget load/store reduction.
  - Status run: the integrated `REPS=11 WARMUP=1` status run stayed
    correctness-clean. `tailchain` moved 2.35x -> 1.64x and is now just outside
    the 1.5x bar.
  - Run note:
    `docs/perf/runs/jit-raw-tail-budget-ssa-2026-07-08.md`.

- [x] Scheduler pending-work scans: replace process-table discovery with a
  mutation-site index.
  - Result: `ring:run/2 1000 50000` moved from 0.238s median to 0.100s
    median, and instructions fell from about 3.23B to 0.84B.
  - Run note:
    `docs/perf/runs/scheduler-pending-work-index-2026-07-08.md`.

- [x] Scheduler continuation ambient context: reuse VM-scoped slot state across
  same-process bursts.
  - Previous state: same-process continuation avoided most empty slot prologues,
    but the helper still reinstalled and cleared VM-scoped thread-local state on
    every logical slot. The fresh `fib` profile showed scheduler
    `run_one_with_same_process_continuation` at 18.24%, with inet inbox cleanup
    and native callback handle drop still visible.
  - Landed follow-up: the continuation helper now keeps the native callback
    handle, VM registries, socket delivery registry, resource owner registry,
    and inet async inbox installed until the helper returns. The pid-bearing
    async slot context still sets and clears per dispatch, and public
    `run_one()` still clears VM-scoped state per slot.
  - Gate cleanup: `InetAsyncInbox::is_empty()` now reads the queued-count
    atomic, so the same-process continuation predicate remains lock-free while
    satisfying clippy's preference for `is_empty()`.
  - Result: interleaved release A/B moved `fib:fib/1 37` median 265 ms ->
    247 ms, `rec_mutual:mf/1 36` 189 ms -> 177 ms, and
    `jit_tailchain:run/1 100000000` 173 ms -> 164 ms. Hardware counters moved
    with wall time: fib cycles 1.2835B -> 1.1770B, mutual cycles 0.8435B ->
    0.7831B, and tailchain cycles 0.8053B -> 0.7553B.
  - Fresh profile: inet inbox cleanup and native callback handle drop are no
    longer visible in the `fib` top rows. The remaining scheduler seam is
    pending-introspection serving, process-table lookups, generated-code
    handoff, and per-dispatch pid slot cleanup.
  - Run note:
    `docs/perf/runs/scheduler-continuation-ambient-context-2026-07-08.md`.

- [x] Scheduler running slot state: carry rare-entry facts and async
  attribution across continuation bursts.
  - Previous state: after ambient-context reuse, the profile still showed
    `Dispatcher::maybe_finish_purge_scan`, `ProcessTable::get_mut`, and
    `async_bif::clear_current_slot` in or near the hot set. OTP keeps the
    current process directly in scheduler state, so the next pass should carry
    the facts the scheduler already has rather than rediscovering them by pid.
  - Landed follow-up: `ProcessBifCtx` now carries `RunningSlotContext`, sampled
    at schedule-in for parked introspection and parked purge scans. The
    dispatcher consumes those facts for native-recursion materialization and
    purge finishing. The GC prepass now uses one task root-size tuple and one
    process GC snapshot instead of repeated same-pid task/table lookups. The
    async-BIF pid attribution slot is also retained across same-pid
    continuation bursts and cleared when the burst guard drops.
  - Result: interleaved release A/B moved `fib:fib/1 37` median 247 ms ->
    240 ms, `rec_mutual:mf/1 36` 168 ms -> 160 ms, and
    `jit_tailchain:run/1 100000000` 162 ms -> 156 ms. Hardware counters moved
    with wall time: fib cycles 1.1911B -> 1.1311B, mutual cycles 0.8004B ->
    0.7782B, and tailchain cycles 0.7516B -> 0.7255B.
  - Fresh profile: `async_bif::clear_current_slot` and
    `Dispatcher::maybe_finish_purge_scan` are gone from the visible top rows.
    The remaining visible split is generated fused body first, then scheduler
    helper, native-recursion resume, and `Dispatcher::run_slot`.
  - Run note:
    `docs/perf/runs/scheduler-running-slot-state-2026-07-08.md`.

- [x] JIT lower-bound subtract overflow cleanup: carry guard facts through hot
  raw state.
  - Previous state: after the running-slot scheduler pass, `fib` generated CLIF
    still guarded `n >= 2` and then emitted signed-overflow deopt branches for
    both `n - 1` and the saved-payload `n - 2`. Those subtracts cannot overflow
    signed i64 after the guard, but the unboxed lattice had no range facts.
  - Landed follow-up: the unboxed lattice now carries lower-bound facts for raw
    `X` and `Y` state. Successful generated comparisons record facts on the
    success edge, raw moves propagate them, typed fused-recursion continuation
    blocks preserve the saved-payload fact, and flushes or unknown writes clear
    the fact with the raw value. `Sub` elides the overflow-deopt branch only
    when a live lower-bound fact proves `raw - literal` cannot underflow.
  - Result: interleaved release A/B moved `fib:fib/1 37` median 232 ms ->
    217 ms, `rec_mutual:mf/1 36` 159 ms -> 155 ms, and
    `jit_tailchain:run/1 100000000` 152 ms -> 132 ms. Hardware counters moved
    harder than wall time: fib instructions 5.1796B -> 4.8286B, mutual
    3.5038B -> 3.2987B, and tailchain 3.6341B -> 2.6830B.
  - Status run: the integrated `REPS=11 WARMUP=1` status run stayed
    correctness-clean. `fib` moved 2.04x -> 1.55x, `mutual` moved 2.23x ->
    1.72x, and `tailchain` moved 1.64x -> 0.82x.
  - Fresh profiles: generated bodies remain first and scheduler
    `run_one_with_same_process_continuation` remains the shared second row.
  - Run note:
    `docs/perf/runs/jit-lower-bound-sub-overflow-2026-07-08.md`.

- [x] Scheduler continuation timing gates and burst-cap tuning.
  - Previous state: after lower-bound subtract cleanup, fresh profiles still
    put generated bodies first and scheduler
    `run_one_with_same_process_continuation` second. The continuation helper
    also had visible clock-read cost on default compute rows.
  - Landed follow-up: the same-process continuation burst cap is now 512, the
    continuation predicate checks all system-monitor features with one relaxed
    feature-mask load, and GC timing is stamped only when the slot is predicted
    to collect and either msacc or the GC system monitor is enabled.
  - Result: focused counters moved in the intended direction. `fib:fib/1 37`
    instructions fell 4.8285B -> 4.7705B, `rec_mutual:mf/1 36` fell 3.2987B
    -> 3.2621B, and `jit_tailchain:run/1 100000000` fell 2.6826B -> 2.6509B.
    The integrated status run stayed correctness-clean: `fib` is 1.51x,
    `tailchain` is 0.77x, and `mutual` is a noisy 2.01x despite positive
    focused counters.
  - Profile check: `clock_gettime` is gone from the visible `fib` top rows.
    The remaining split is generated fused body first, scheduler helper second,
    then JIT entry/resume and `Dispatcher::run_slot`.
  - Rejected adjacent shape: filtering immediate terms out of scheduler GC
    root snapshots regressed `fib:fib/1 37` hard, raising instructions from
    4.8285B to 6.0396B. Do not re-pick immediate-root filtering without a
    different generated shape and a counter proof.
  - Run note:
    `docs/perf/runs/scheduler-continuation-timing-gates-2026-07-08.md`.

- [x] Scheduler continuation cache gates.
  - Previous state: after the timing-gate pass, fresh release profiles still
    had generated bodies first and scheduler
    `run_one_with_same_process_continuation` second: `fib` 47.79% / 19.54%,
    `rec_mutual` 44.39% / 29.36%, and `tailchain` 49.44% / 22.62%.
  - Landed follow-up: same-process continuation bursts retain `Running`
    status, reuse slot-entry trace/save-calls caches only when the process
    table still matches the task cache and no rare entry work is parked, guard
    scheduler trace hooks on the slot-local trace cache, and skip diagnostics
    already proved disabled by the continuation predicate.
  - Result: focused counters moved across all three compute recursion rows.
    `fib:fib/1 37` instructions fell 4.7685B -> 4.6835B,
    `rec_mutual:mf/1 36` fell 3.2621B -> 3.2071B, and
    `jit_tailchain:run/1 100000000` fell 2.6524B -> 2.6052B. Cycles fell
    1.0159B -> 0.9881B, 0.6951B -> 0.6791B, and 0.6010B -> 0.5872B
    respectively.
  - Profile check: generated bodies remain first and scheduler continuation
    second. The post-change rows are `fib` 47.69% / 22.18%, `rec_mutual`
    48.12% / 20.89%, and `tailchain` 46.89% / 20.15%.
  - Run note:
    `docs/perf/runs/scheduler-continuation-cache-gates-2026-07-08.md`.

- [x] Scheduler post-dispatch slot join.
  - Previous state: after continuation cache gates, fresh profiles still had
    generated bodies first and scheduler continuation second: `fib` 49.96% /
    22.52%, `rec_mutual` 50.55% / 20.79%, and `tailchain` 45.51% / 20.08%.
    The dumped CLIF did not expose a shared generated-body target for `fib` and
    `rec_mutual`; the concrete tailchain return-materialization smell is lower
    priority because tailchain is already inside the bar.
  - Landed follow-up: the scheduler snapshots post-dispatch task facts from
    the already-dequeued task, charges reductions and builds rare diagnostic
    MFA terms from those snapshots, and combines reduction-yield resume-IP
    update, priority sync, and continuation cache proof into one pool touch.
  - Result: focused counters moved across all three compute recursion rows.
    `fib:fib/1 37` instructions fell 4.6845B -> 4.6684B,
    `rec_mutual:mf/1 36` fell 3.2071B -> 3.1989B, and
    `jit_tailchain:run/1 100000000` fell 2.6052B -> 2.5983B. Cycles fell
    0.9842B -> 0.9766B, 0.6774B -> 0.6753B, and 0.5859B -> 0.5783B
    respectively.
  - Profile check: generated bodies remain first, and scheduler continuation
    remains a shared second row.
  - Run note:
    `docs/perf/runs/scheduler-post-dispatch-slot-join-2026-07-08.md`.

- [x] Current-process receive key and resident local-pid send lane.
  - Previous state: the standalone receive-marker implementation was
    correctness-clean but counter-negative because the reserve opcode still
    rediscovered the current process through `ProcessTable`. OTP's receive
    opcodes operate on `c_p`, and local pid send looks up the target process
    once before `erts_send_message`.
  - Landed follow-up: `ProcessBifCtx` carries a cached `LocalPidKey` for the
    running process, receive hot paths use that key for ingest, peek,
    save-pointer movement, token consume, timer cancellation, wait timeout, and
    signal drain, and `op_send` has a guarded resident local-pid USER send lane.
  - Result: this is a modest retained process-row move, not a bar-crossing
    event. `ring:run/2 1000 50000` counters fell 310.342M -> 307.467M cycles
    and 824.824M -> 811.916M instructions. `ping_pong_bench:run/1 100000`
    cycles fell 3.943980B -> 3.921725B with flat instructions and flat median
    wall time.
  - Current status run: correctness-clean, with `gen_server` at 5.81x, `ring`
    at 4.03x, `sieve` at 11.19x, `fib` at 1.50x, and `mutual` at 1.90x.
  - Run note:
    `docs/perf/runs/scheduler-current-pid-send-2026-07-08.md`.
  - Rejected follow-up: passing the caller seq-trace-token-present bit from
    `op_send` and using the target `LocalPidKey` inside
    `try_deliver_local_pid_user_fast` was correctness-clean but counter-negative.
    `ring:run/2 1000 50000` stayed flat by timing, while hardware counters
    regressed from 299.364M -> 304.433M cycles and 770.577M -> 809.193M
    instructions. Do not re-pick that local-send-key shape without generated or
    assembly-level evidence that the extra interpreter-side work is gone.

- [x] Resident local monitor/demonitor disjoint table access.
  - Previous state: fresh `gen_server` profiles still showed
    `SignalDispatch::demonitor`, `process::demonitor_impl`, and monitor setup
    work. OTP's `gen:call` path really does create an alias monitor, receive
    the alias reply, then call `erlang:demonitor(Ref, [flush])`, so this is on
    every request.
  - Landed follow-up: `LocalPidMap` exposes a disjoint mutable lookup for two
    packed local pid keys. `ProcessTable::monitor` and `ProcessTable::demonitor`
    use it for distinct resident local processes, keep observer-only cleanup
    for dead or remote targets, and handle self-monitor demonitor explicitly.
  - Correctness result: focused process monitor/demonitor tests and BIF-level
    demonitor tests pass. A new self-monitor demonitor test verifies that both
    `monitors_out` and `monitors_in` are cleared.
  - Perf result: `ping_pong_bench:run/1 100000` median moved 796 ms -> 784 ms,
    and `ping_pong_bench:run/1 300000` median moved 2375 ms -> 2305 ms.
    Hardware counters on the 100000 row fell 3.952793B -> 3.888825B cycles,
    11.504170B -> 11.415046B instructions, and 2.139M -> 1.940M branch misses.
  - Control: `ring:run/2 1000 50000` timing was noisy-positive, but counters
    were mixed. Treat this as a `gen_server` path win, not a ring fix.
  - Current status run: correctness-clean, with `ring` at 2.51x, `sieve` at
    9.80x, `fib` at 1.46x, `gen_server` at 9.31x, and `mutual` at 1.73x. The
    `gen_server(1000)` status row remains startup-subtraction sensitive.
  - Run note:
    `docs/perf/runs/process-monitor-demonitor-disjoint-2026-07-08.md`.

- [x] Process-row local probe batch after resident monitor/demonitor.
  - Previous state: after resident monitor/demonitor disjoint access, `ring`
    and `gen_server` still had process-op work spread across scheduler
    dispatch, `op_loop_rec`, `op_wait`, `op_remove_message`, `op_send`,
    boxed term clone/drop, alias lookup, and ambient cleanup.
  - Rejected receive-candidate ownership: carrying an owned receive candidate
    across `LoopRec` / `RemoveMessage` was correctness-clean, but raised both
    `ring:run/2 1000 50000` and `ping_pong_bench:run/1 100000` counters.
    The ownership machinery cost more than the clone it removed.
  - Rejected borrowed local-pid send: avoiding the target clone for the guarded
    local `Pid ! Msg` path was correctness-clean, but interleaved `ring`
    wall time moved against the candidate.
  - Rejected scheduler VM ambient split: holding VM-scoped ambient state across
    `run()` / `run_entry()` and clearing only pid-specific async state was
    correctness-clean, but `ring` and `gen_server` cycles moved the wrong way
    after the accidental helper clone was removed.
  - Rejected alias active fast check: using the owner's local
    `alias_monitors_out` set as proof that a `{alias, demonitor}` reply alias
    was still active reduced little and made the longer `gen_server` row slower.
  - Rejected generated-body side probe: folding zero and one `select_val` arms
    to a common label reduced `rec_mutual` instructions and branches but raised
    cycles and wall time.
  - Interpretation: the remaining process rows need a coherent process-op JIT
    or process-slot context move, not another isolated clone, lookup, or ambient
    guard. `Send`, `LoopRec`, `RemoveMessage`, `Wait`, and `WaitTimeout` need
    one shared process context story before process-op JIT admission can be a
    real row move.
  - Run note:
    `docs/perf/runs/process-row-negative-probes-2026-07-08.md`.

- [ ] `ring` / `gen_server`: process-op JIT or process-slot context join.
  - Evidence: DREAM's Cranelift JIT still rejects `Send`, `LoopRec`,
    `RemoveMessage`, `Wait`, and `WaitTimeout`; the JIT execution context has
    no `ProcessBifCtx`, scheduler wake path, receive timer state, or process
    table access. OTP's receive/send paths operate from current process state,
    while DREAM crosses the interpreter process-op seam for every message path
    operation.
  - First process-op JIT result: a coherent first receive/send subset now
    exists as a lab path behind `DREAM_JIT_PROCESS_OPS`, but it is default-off.
    With the path enabled, `ring:run/2 1000 50000` regressed from a 70 ms
    median to 90 ms and hardware counters rose from 771M to 1.077B
    instructions. `gen_server` stayed roughly neutral on instructions but lost
    branch misses and runtime stability. The generated path still exits through
    process reconstruction often, pays C-ABI shims, and leaves interpreter
    receive rows visible.
  - Candidate shape: extend native execution with the process context needed
    by these opcodes, then admit a real send/receive subset together. The next
    attempt should be a native current-process slot or typed/raw receive-state
    path, not another shim-only lowering. Do not land `Send` alone if it cannot
    share wakeups, receive state, signal drain, and timer semantics with the
    receive opcodes.
  - Guardrails: preserve signal priority, selective-receive miss/restore
    semantics, save-pointer stability, receive-timer cancellation,
    trace/seq-trace ordering, and `{alias, demonitor}` deactivation behavior.
  - Measurement plan: use longer `ring` and `ping_pong_bench` focused rows,
    hardware counters, and interleaved wall time. The negative batch showed
    that lower instructions can still lose cycles and runtime.
  - Run note:
    `docs/perf/runs/jit-process-receive-loop-gated-2026-07-08.md`.

- [x] `sieve`: whole list-comprehension helper still ran as interpreted
  list/rem recursion.
  - Evidence: after process-op JIT gating, full status still had `sieve` at
    8.78x, and the focused `sieve:run/1 8000` profile was dominated by
    interpreter dispatch, `tagged::view`, `op_gc_bif2`, `Term::clone`/drop,
    `store_register`, `get_list`, and `put_list` work rather than generated
    body time.
  - OTP comparison: BeamAsm fuses common `is_nonempty_list` plus `get_list`
    pairs, lowers list construction natively, and lowers `erlang:rem/2` through
    native arithmetic with generic fallback.
  - Landed result: `dreamvm-jit-cranelift` recognizes the exact private helper
    shape for `[X || X <- Rest, X rem P =/= 0]` and compiles it to one native
    helper call. The shim admits only proper fixnum lists with a nonzero fixnum
    divisor, charges reductions from the admitted IR costs, builds the output
    list after the scan succeeds, and deopts every other case to the existing
    interpreter path.
  - Focused A/B: `sieve:run/1 2000` median moved 30 ms -> 26 ms, and
    `sieve:run/1 8000` median moved 73 ms -> 37 ms. Hardware counters on the
    status-sized row moved cycles 76.002M -> 62.001M and instructions
    231.414M -> 140.767M.
  - Current status run: correctness-clean, with `sieve` now at 1.42x PASS.
    The remaining FAIL rows are `ring` at 1.52x, `gen_server` at 5.05x, and
    `mutual` at 1.57x.
  - Run note:
    `docs/perf/runs/jit-list-filter-rem-loop-2026-07-08.md`.

- [x] `ring` / `gen_server` / recursion rows: scheduler continuation
  predicate still crossed default-off trace and observability helpers.
  - Evidence: the fresh `rec_mutual:mf/1 36` profile still showed
    `run_one_with_same_process_continuation` second, with
    `has_pending_ip_traces`, `system_monitor_any_on`, and scheduler trace
    teardown visible in the continuation path.
  - Result: same-process continuation admission now skips the IP-trace
    thread-local when no IP-tracer port exists, and it reads the default-off
    msacc, scheduler wall time, system profile, and system monitor atomics
    directly from VM registries. OTP's scheduler hot path similarly treats
    disabled observability as predicate bits rather than work to rediscover
    inside the compute slot.
  - Focused result: `ping_pong_bench:run/1 100000` median moved 800 ms ->
    788 ms, with cycles 3.9001B -> 3.8287B. `ring:run/2 1000 50000` median
    moved 73 ms -> 69 ms, with cycles 301.698M -> 299.223M. Tailchain counters
    moved in the right direction despite a noisy median. `mutual` instructions
    fell slightly but cycles rose, so this is a process/scheduler row win rather
    than a mutual closer.
  - Current status run: correctness-clean, with `sieve`, `factorial`, `fib`,
    `tailchain`, `callext`, and `callext_bif` still inside the bar. The
    remaining FAIL rows are `ring` at 2.71x, `gen_server` at 6.00x, and
    `mutual` at 1.59x. `ring` and `gen_server` remain status-row noisy because
    the C-BEAM compute baselines are below 2 ms in this run.
  - Rejected adjacent shape: carrying typed fused-recursion continuation length
    as a byte offset removed the hot `len * 8` address calculation in CLIF, but
    regressed `rec_mutual:mf/1 36` 146 ms -> 153 ms and `fib:fib/1 37`
    209 ms -> 218 ms. The added cap and exit conversions increased code size
    and register pressure.
  - Run note:
    `docs/perf/runs/scheduler-continuation-predicate-gates-2026-07-08.md`.

- [x] `gen_server`: runtime-BIF dispatch guard before argument cloning.
  - Evidence: the focused `ping_pong_bench:run/1 100000` profile still showed
    `Dispatcher::try_intercept_runtime_bif`, `Vec<T>::from_iter`,
    `BifTable::lookup`, and `ProcessBifTable::lookup` before the actual
    process-BIF work. Direct process-BIF call sites already carry cached
    process-BIF indices, but they still paid the runtime-intercept probe first.
  - Result: `try_intercept_runtime_bif` now checks a conservative MFA guard
    before cloning X-register arguments. Runtime `erlang` and `erts_internal`
    BIFs still take the same intercept path; ordinary process BIFs fall through
    to process-BIF dispatch without the argument Vec.
  - Focused result: `ping_pong_bench:run/1 100000` mean wall time moved
    792.4 ms -> 777.9 ms, with cycles 3.8617B -> 3.8077B and instructions
    10.8933B -> 10.7808B. `ring` was neutral, and `mutual` counters were
    slightly positive despite noisy wall time.
  - Rejected adjacent shape: a thread-local `Cell<bool>` nonempty flag for
    pending trace queues helped short-ring counters slightly, but it worsened
    the cleaner gen-server counter signal. It was reverted.
  - Current status run: correctness-clean, but startup-subtraction noise on
    this busy host made the tiny rows jump. Treat the full status table as a
    snapshot, not a clean A/B signal. Focused counters are the decision signal
    for this row.
  - Run note:
    `docs/perf/runs/runtime-bif-dispatch-guard-2026-07-08.md`.

- [x] `ring` / `gen_server`: interpreted small tuple construction still built
  a temporary Vec.
  - Evidence: the fresh `ping_pong_bench:run/1 100000` profile after the
    runtime-BIF guard still had `Term::clone` at 6.49%, clone work under
    `dispatch::data::put_tuple` at 2.63%, and boxed-term drop rows at 3.14%.
    DREAM's interpreted `put_tuple` built a `Vec<Term>` for every arity, then
    converted that Vec into the inline small-tuple representation.
  - OTP comparison: OTP's `put_tuple2` instruction writes the arity word and
    tuple elements directly to `HTOP`, and BeamAsm emits direct stores into
    the tuple payload. The DREAM equivalent is to build the common inline
    tuple payload directly rather than route through a temporary Vec.
  - Result: `Term::tuple4` now joins the existing `tuple2` and `tuple3`
    constructors. Interpreted `put_tuple` and the JIT `shim_put_tuple` route
    arities 2, 3, and 4 through direct constructors while preserving operand
    evaluation order.
  - Focused result: `ping_pong_bench:run/1 100000` median moved 790 ms to
    780 ms, with cycles 3.8461B to 3.7757B and instructions 11.2934B to
    11.1803B. `ring:run/2 1000 50000` median moved 76 ms to 69 ms, with cycles
    316.171M to 307.250M and instructions 812.211M to 803.827M.
    `rec_mutual:mf/1 40` was a neutral control: cycles fell slightly and
    instructions stayed flat.
  - Profile check: post-change `ping_pong_bench` shows clone work under
    `put_tuple` down to 1.09%. The remaining process-row work is receive,
    demonitor, message copy, tuple extraction, and boxed-term clone/drop.
  - Run note:
    `docs/perf/runs/small-tuple-direct-construction-2026-07-08.md`.

- [x] `gen_server`: `monitor/3` reparsed OTP `gen:call`'s fixed
  `[{alias,demonitor}]` option shape on every request.
  - Evidence: the post-small-tuple `ping_pong_bench:run/1 100000` profile still
    showed `parse_monitor_opts` through `dreamvm_term::tagged::view` at about
    0.60% on the process path.
  - OTP comparison: OTP `lib/stdlib/src/gen.erl` uses
    `erlang:monitor(process, Process, [{alias,demonitor}])` for the `gen:call`
    request alias. DREAM keeps the general monitor option parser for all other
    shapes and recognizes only this exact single-cons list up front.
  - Result: `parse_monitor_opts` now returns the `Demonitor` alias mode
    directly for the exact `[{alias,demonitor}]` shape. Mixed options,
    duplicate options, custom tags, priority, and invalid lists still go
    through the existing parser.
  - Focused result: `ping_pong_bench:run/1 100000` mean moved 777.0 ms to
    768.8 ms, with cycles 3.8062B to 3.7999B and instructions 11.1804B to
    11.1764B. `ring:run/2 1000 50000` was noisy-positive by wall time and
    cycles, while `rec_mutual:mf/1 40` stayed neutral as a JIT/body control.
  - Profile check: fresh `ping_pong_bench` no longer shows `parse_monitor_opts`
    in the visible no-children report; `bif_monitor_3_inner` itself is down in
    the 0.13% row.
  - Run note:
    `docs/perf/runs/monitor-alias-demonitor-fast-path-2026-07-08.md`.

- [x] Rejected `gen_server` / `ring`: empty demonitor flush gates.
  - Candidate: skip `flush_down_message` when the mailbox message count is
    zero, and skip `flush_down_signal` when the signal count is zero.
  - Evidence for trying it: OTP `gen.erl` calls `erlang:demonitor(ReqId,
    [flush])` on the same request-alias paths, and the fresh profile had
    `demonitor/2` at about 4.3% inclusive. The common successful reply path
    usually has no DOWN to flush.
  - Focused result: `ping_pong_bench:run/1 100000` moved 789.5 ms to 784.7 ms
    by wall time and 3.8267B to 3.8040B cycles, but `ring:run/2 1000 50000`
    regressed 67.6 ms to 77.3 ms by wall time and 306.541M to 307.827M cycles.
    `rec_mutual:mf/1 40` also moved the wrong way on cycles.
  - Decision: do not keep. This is another example where a plausible
    process-row micro-gate has too much code-layout or branch-shape cost
    relative to the narrow gen_server gain.

- [x] `gen_server`: dynamic process-BIF fallback lookup allocated strings.
  - Evidence: fresh `ping_pong_bench:run/1 100000` profiles still showed
    `ProcessBifTable::lookup` and `BifTable::lookup` rows under
    `op_call_ext`. Direct call sites already carry cached process-BIF indices,
    but dynamic fallbacks still went through the table lookup.
  - OTP comparison: OTP BIF dispatch is indexed by atoms/export entries. It
    does not allocate module/function strings for each hot lookup.
  - Result: `ProcessBifTable` now stores a nested static-string index
    (`module -> function -> arity -> slot`) built from the inventory
    registrations. `lookup(&str, &str, u32)` no longer allocates strings.
  - Focused result: `ping_pong_bench:run/1 100000` mean moved 776.3 ms to
    752.9 ms, with cycles 3.8204B to 3.7179B and instructions 11.1764B to
    10.9485B. `ring` and `rec_mutual` were mixed on cycles and wall time but
    retired fewer instructions/branches.
  - Run note:
    `docs/perf/runs/process-bif-static-index-2026-07-08.md`.
