# General/mutual recursion in the JIT -- the deopt-side-table (design)

- **Lever**: JIT-compile general non-tail recursion (`fib(N) -> fib(N-1) +
  fib(N-2)`) and mutual recursion (`a -> b -> a`) as native code, so the hot
  recursion spine runs native instead of interpreted. This is the last open S3b
  increment-2+ item and the JIT's documented **correctness cliff**.
- **Status**: DESIGN (this doc). NOT implemented -- it is deliberately not being
  rushed to `main` behind `unsafe-jit`, because a subtly-wrong deopt
  reconstruction is a BEAM-compat correctness bug (DREAM's #1 non-negotiable) or a
  memory-safety bug on the native stack. This doc is the design-first step so the
  implementation is a careful, validated, focused effort.

## Why the simple approaches don't work (the proof that forces the side-table)

The native JIT->JIT call mechanism already exists (`compiler.rs` -- a value-
returning `call` with status propagation) and the leaf/inline codegen is proven.
The blocker is NOT the call; it is that a native recursion has **no yield point
between calls**, so a deep recursion (a) monopolizes the scheduler and (b) can
overflow the machine stack. Two "simple" fixes were analyzed and rejected:

- **Cap-and-re-run (no side-table).** Allow recursive native calls, keep the
  region PURE, count native calls in the frame, and DEOPT past a work cap `K`;
  the interpreter then re-runs the whole call from the outermost args (sound,
  because the region is pure). Correct and stack-safe (`K` bounds max native
  depth), but the perf profile is wrong:
  - recursion `< K` calls -> native win;
  - recursion `~= K` calls -> up to **2x regression** (the `K` native calls are
    wasted, then the full interp re-run pays again);
  - `fib` at any realistic N (`fib(20)` = 13k calls, `fib(30)` = 1.3M) far exceeds
    any stack-safe `K`, so it **always** deopts + re-runs -> the headline
    recursion workload gets zero benefit and pays the waste.
  Conclusion: cap-and-re-run regresses exactly the workload the lever targets.
- **Depth cap.** Bounds native stack depth but NOT work: `fib(30)` has depth 30
  (< any cap) yet 1.3M calls, so it would run 1.3M native calls in ONE slot
  without yielding -- a scheduler-fairness violation. Rejected.

Both fail for the same root reason: on budget/stack exhaustion the recursion must
**yield and resume where it left off**, not re-run from scratch. Resuming a native
recursion mid-flight is exactly what the deopt side-table provides.

## What the side-table must do (the real design)

At every native recursive call site (and any other potential mid-region yield
point), record the mapping needed to reconstruct interpreter state:

- **native return address / call-site id -> BEAM `ip`** to resume at.
- **the live X/Y register set** at that point. X is easy: the JIT already runs
  over the process X-bank (shared), so X is live in the process on a yield. Y is
  the open question -- a recursive frame's Y locals live on the JIT's per-thread
  scratch Y-stack (not process-owned), so they are lost on a yield. Recursion
  therefore ALSO needs process-owned, GC-visible Y frames per native activation
  (a real native call stack whose frames the collector can scan), OR a spill of
  each activation's live Y into a process-owned structure at the yield point.
- **the native call chain** (the stack of in-flight recursive activations), so
  resume can either rebuild the native stack or hand each pending activation back
  to the interpreter in order.

Two implementation shapes to evaluate:

1. **Yield = unwind-to-interp.** On budget exhaustion, walk the native activation
   chain from innermost to outermost, and for each hand its `(ip, X, Y)` back to
   the interpreter as a normal call frame; the interpreter then continues the
   whole computation (with proper reduction charging + yielding) from that
   reconstructed stack. Resume is a pure-interpreter continuation -- no native
   re-entry. Simpler resume; the native win is only the pre-yield portion.
2. **Resumable native frames.** Keep the native stack suspended and re-enter it
   next slot. Faster resume but requires the native ABI to be suspend/resume-safe
   (a continuation-style native stack), which is substantially more machinery and
   more unsafe surface.

Shape (1) is the recommended first target: it reuses the interpreter as the
resume engine (no new native re-entry ABI), and the correctness question reduces
to "is the reconstructed interp stack equivalent to what the interpreter would
have built natively?" -- directly checkable by the differential oracle.

## GC + reduction correctness

- **GC**: every in-flight activation's live Terms must be GC roots at the yield
  (the collector runs at the slot boundary). Under the current leaf model X is
  rooted (process bank) but the scratch Y is not -- so recursion needs each
  activation's Y in a process-owned, scanned structure. This is the memory-safety
  crux: a missed root is a UAF.
- **Reductions**: charge per native recursive call (mirroring the interpreter's
  per-call cost) so a native recursion's reduction DENSITY matches the interpreter
  and it yields at the same cadence -- consistent with the iter_cost-parity work
  already landed for loops.

## Validation plan (before ANY merge to `main`)

1. Differential oracle: `fib`, mutual `a/b`, linear list recursion, deep + shallow
   N, across both the C4-flip states -- JIT result == interpreter result.
2. Fairness: a deep recursion under a small budget must YIELD (not run to
   completion), and resume to the correct final result across many yield/resume
   cycles (the S3b fairness-test pattern, extended to recursion).
3. GC-survival: a recursion whose activations hold heap Terms (conses/tuples)
   across a forced slot-boundary GC must not corrupt or lose them (Miri/ASan-grade
   if available; differential + stress otherwise).
4. Perf A/B: `fib`/mutual at realistic N, JIT vs interp, must show a net win with
   NO regression band (the property cap-and-re-run fails).

Only past all four does `unsafe-jit` recursion enter `main`. Until then the `Call`
cycle guard (`native_callable`) stays -- recursion remains `interpreter_only`,
which is correct (just not accelerated).

## Empirical result: the cap-and-re-run shortcut is UNSOUND under the live hook (2026-07-01)

A full work-capped self-recursion was IMPLEMENTED and validated in isolation
(preserved on branch `perf/jit-self-recursion`, commit message has the detail):
`region_inlinable` accepts a depth-1 self-`Call`; `emit_instrs` lowers it to a
reduction-charged native self-call that deopts when the budget is spent;
`plan_native_targets` skips the self-label; plus Y-register BIF-operand support
(spill a Y source to scratch X via `move_y_x`) so `fib`'s Y-frame `+` compiles.
Under `run_or_interpret` (no live hook) it is CORRECT: `fib(0..25)`,
`factorial(20)`, and a self-recursive list-walker all match the interpreter
(shallow completes natively; deep deopts + re-runs).

**But it CRASHES under the live hook (SIGABRT).** This is the load-bearing
finding -- empirical, not analytical. When a self-recursive function deopts,
`execute_jit` re-runs it with `call_function`; the interpreter's `op_call` then
routes the SAME self-recursive function BACK into the JIT hook, which deopts
again -> `call_function` -> `op_call` -> hook -> ... infinite loop -> stack
overflow. And even suppressing the JIT for the duration of a deopt re-run (a
thread-local the hook checks -- the obvious fix) only trades the crash for a
FAIRNESS violation: the re-run then executes the ENTIRE deep recursion
synchronously in `call_function` with no scheduler yield, monopolizing the
scheduler thread.

**Conclusion (now empirical): the deopt-RE-RUN model is fundamentally wrong for
recursion. The deopt must SUSPEND-and-RESUME in the scheduler, not re-run from
the outermost args.** That is exactly the deopt side-table (below) -- the crash
is the proof that the shortcut cannot be made both sound and fair. The attempt
is preserved so the real effort starts from working codegen + Y-reg support + a
precisely-located constraint, not a blank page.

### Why even the "suppress JIT during the re-run" fix fails (code-grounded)

Tracing the interpreter's `op_call` hook integration (`dreamvm-interp/src/lib.rs`
~11914) closes the argument. `LeafJitOutcome::Ran(result)` does
`x_regs[0] = result?; ip += 1` -- so if the deopt re-run's `call_function`
YIELDS, the `Yielded` propagates and re-dispatch re-enters `op_call` at THIS
call's args, restarting the recursion from scratch (the partial native
computation is gone) -> a deep recursion never makes progress. The only other
option is `call_function` driving the ENTIRE deep recursion to completion
synchronously with no yield -> it monopolizes the scheduler thread (a single
`fib(40)` would block every other process on that scheduler for 100M+ calls).

So the deopt-RE-RUN model has NO sound-and-fair form for recursion: yield loses
progress, no-yield monopolizes. Suspend-and-resume (this side-table) is not one
option among several -- it is the ONLY correct design. That is the complete,
code-grounded justification for the S3c/S6 effort below.

## Foundation landed: the deopt backstop (2026-07-01)

The first building block is in place: a **deopt backstop** in the live hook
(`CraneliftLeafJit`). A compiled leaf that re-runs in the interpreter (a
`JITFRAME_DEOPT` -- a type-specialization miss) is counted per MFA, and after
`JIT_DEOPT_DEMOTE_THRESHOLD` deopts it is demoted to `interpreter_only` (removed
from `compiled` + marked; `try_call` returns `InterpreterOnly` early for a demoted
key, so it is stable). `execute_jit` signals the deopt via a thread-local read by
the hook -- its signature and the `run_or_interpret` caller are untouched. This is
sound (the interpreter is always a correct executor) and it does double duty:

1. It hardens the SHIPPED Tier-2 fast paths (arithmetic + comparison guards)
   against deopt-thrash -- a float/bignum-heavy leaf that guard-misses the fixnum
   path every call now stops paying the wasted native entry after a bounded number
   of deopts. Test: `deopt_backstop_demotes_a_persistently_deopting_leaf`
   (`arith:add(1.5, 2.5)` -> always deopts -> demoted, result correct throughout).
2. It is exactly the mechanism a work-capped native recursion needs to SELF-CORRECT
   the deep case: a recursion that repeatedly exceeds its budget (deopts) is demoted
   to `interpreter_only`, bounding the cap-and-re-run regression to a few initial
   deopts rather than paying it forever. So even the interim (pre-side-table)
   recursion increment is now backstopped.

## Relationship to the shipped work

Self-tail recursion (the universal BEAM loop idiom) is ALREADY native (S3b
increment 1, `jit-s3b.md`) -- that covers accumulator loops. This lever is the
NON-tail recursion class. The two S3b increment-2+ siblings are closed:
iter_cost parity landed, and loop-carried Y was resolved as a non-case (BEAM tail
calls always clean their frame). This deopt-side-table is the remaining piece.

## CONCRETE Shape-1 design (2026-07-02) -- the implementation spec

A full code-read of the interpreter's stack model + the JIT execution machinery
collapses the "side-table" to something much simpler than the original sketch.
The three load-bearing facts:

1. **The interpreter's stack is already a reified side-table.** DREAM separates
   the CP into `ProcessImpl::call_stack: Vec<ReturnFrame>` (fields: `return_ip`,
   `return_module: Option<Arc<DreamModule>>`, `caller_y_top`, `return_trace`) and
   the Y frames into `y_stack: Vec<Term>` + the `y_top` watermark. `op_call`
   pushes `{return_ip: ip+1, return_module: None, caller_y_top: y_top}`. So
   "hand each activation back to the interpreter" = push ReturnFrames + extend
   `y_stack` -- no new interpreter machinery.
2. **The shim execution model is instruction-boundary faithful.** Every admitted
   instruction loads its operands from and stores its result to the live X/Y
   slabs (Tier-2 fixnum ops guard BEFORE storing; `shim_allocate` checks
   capacity BEFORE writing). There is no cross-instruction register caching (the
   cross-op unboxed lattice is deferred). Therefore at ANY instruction boundary,
   `(X bank, native Y stack)` IS the complete interpreter state -- any
   non-completing instruction is a valid resume point, and "reconstruct live
   X/Y" is trivial: X is already the process's own bank (frame-reuse), Y is a
   contiguous slice per activation.
3. **Both Y conventions are identical.** Interp `Y(i) = y_stack[y_top-1-i]`;
   shims `Y(i) = y_regs[y_len-1-i]`. A spilled native frame slice
   `y_regs[base..base+len]` appends verbatim to the interp `y_stack`.

**The uniform unwind rule: `resume_ip` = the module-level ip of the instruction
that could not complete natively; that instruction has NOT observably executed;
spill every live activation's Y frame; the interpreter re-executes from
`resume_ip` on the reconstructed stack.** Every non-OK exit reduces to this:

- budget spent at a self-call site -> resume AT the `Call` (interp re-executes
  `op_call`, which re-enters the hook next burst/slot);
- a callee's unwind propagating through a call site -> the caller spills its own
  frame with `resume_ip = call_ip + 1` (where it continues when the callee's
  result eventually returns through the interp `Return`);
- Tier-2 fixnum guard miss / Mul overflow -> resume AT the arithmetic op (the
  interpreter runs the generic/bignum path);
- unguarded BIF raise (`fail=0`) -> DROP the shim's exception object, resume AT
  the BIF; the interp re-executes it and raises with the full reconstructed
  stacktrace (sound: the region is pure and the raise deterministic);
- `FuncInfo` reached (no clause matched) -> resume AT `FuncInfo`; interp raises
  function_clause;
- `shim_allocate` slab-full -> resume AT the `Allocate` (this is also the
  natural native DEPTH cap for allocating recursions);
- S3b loop backedge budget check, when the function ALSO body-recurses -> unwind
  at the backedge `CallOnly` ip (y_open==0 there, proven).

**No persistent side-table is needed.** The spill buffer lives only inside the
hook call: `execute_jit` returns `LeafJitOutcome::Unwound { frames }` (a new
outcome variant; `UnwoundFrame { resume_ip: usize, y_frame: Vec<Term> }`,
innermost-first), and the `op_call`/`op_call_only`/`op_call_ext` handlers
reconstruct into the process stack IMMEDIATELY, before returning to the
dispatch loop. GC runs only at dispatch boundaries, so the terms are rooted
(process `y_stack`) before any collection can observe them -- the GC-survival
crux is solved by construction, not by a scanned side structure.

### Reconstruction (the op_call Unwound arm)

```text
push ReturnFrame { return_ip: ip+1, return_module: None,
                   caller_y_top: y_top }          # the call being made
for act in frames outermost->innermost:            # frames.iter().rev()
    y_stack[y_top..y_top+len] = act.y_frame        # verbatim slice, mirrors
    y_top += len                                   #   op_allocate_local growth
    if act is not innermost:
        push ReturnFrame { return_ip: act.resume_ip, return_module: None,
                           caller_y_top: y_top }   # act's pending call
    else:
        ip = act.resume_ip                          # the faulting instruction
then: if process.fcalls <= 0 -> Err(Yielded { resume_ip: ip })  # budget unwind
      else -> Ok(Continue)                          # deopt unwind: keep running
```

Site variants: `op_call_only` pushes NO entry frame (tail semantics -- act_0
returns through the pre-existing caller frame; `y_top` at a tail call equals the
caller's watermark, so `caller_y_top` restore stays consistent). `op_call_ext`'s
entry frame carries `return_module: Some(old cur_module)` and switches
`cur_module` to the target module before reconstruction (all resume ips are
target-module-level). Every handler MUST reconstruct -- dropping the frames
loses the computation (X was clobbered by the native run). `run_or_interpret`
(standalone, no process) is the one exception: it re-runs from its saved args
(sound: pure region; it is a test/bench-only path).

### Codegen

- Per-instruction static Y depth: a linear pass computes the pre-instruction
  `y_open` and VERIFIES label consistency (record the running depth at each
  branch target; mismatch or unverifiable join -> reject the region,
  interpreter-only). This turns the S3b linear-scan assumption into a checked
  invariant. Spill length at any unwind site is a compile-time constant.
- In recursion mode, the shared `deopt_block` is shadowed PER INSTRUCTION by a
  small cold block: `shim_spill_frame(frame, ctx, resume_ip_const, len_const);
  return JITFRAME_UNWIND` -- so every existing `brif(.., deopt_block, ..)` arm
  picks up the per-site constants with no per-arm edits. `FuncInfo`'s direct
  `return DEOPT` and the backedge yield target are converted the same way.
- Self-call lowering (ported from the preserved `perf/jit-self-recursion`
  branch): charge `iter_cost` (the S3b `StandardCost` body sum -- overcharges a
  multi-call body, which is the safe direction) against `frame.fcalls` at each
  self-call site; spent -> unwind AT the call; else native self-call, and a
  non-zero returned status spills this activation's frame (`resume_ip =
  call_ip+1`) and propagates. Statuses inside a recursive region are only
  {OK, UNWIND}: every deopt/exception source is converted, so the unsound
  DEOPT-re-run can never fire. Defensive never-taken paths (end-of-function
  fallthrough) return a distinct `JITFRAME_BAIL`; the hook handles BAIL by
  marking interpreter_only FIRST and then re-running from saved args (pure ->
  sound; mark-first breaks any re-entry cycle).
- `shim_spill_frame` MOVES the frame slice out (`ptr::read` + nil write, no
  clone, no drop) into the ctx-carried `Vec<UnwoundFrame>`; `y_len -= len`.
- Y-register BIF operands (fib's `+` reads a saved operand from Y): port the
  branch's `materialize_two/one` spill-to-scratch-X via `move_y_x`. The pdict
  rejection stays. Comparisons keep their X/literal-only restriction.
- **Burst clamp** (bounds the native machine stack with ZERO per-call cost):
  for a recursive function, `try_call` runs `execute_jit` on
  `min(fcalls, JIT_RECURSION_BURST)` (default 2048, env-tunable
  `DREAM_JIT_RECURSION_BURST`) and writes back the consumed amount. Budget
  bounds work AND depth (every self-call charges >= 1); slab capacity bounds
  allocating depth harder (256 slots). A mid-slot burst exhaustion unwinds
  WITHOUT yielding (real fcalls > 0 -> `Ok(Continue)` -> the next `op_call`
  re-enters with a fresh burst); only real-budget exhaustion yields. fib(35)
  (depth <= 35) unwinds a <=35-frame chain every ~2048 reductions -- amortized
  noise. Deep LINEAR recursion alternates native descent bursts with
  interp-executed returns (the known Shape-1 trade).

### Admission (increment 1: SELF-recursion only)

Recursion mode engages when the head contains a depth-1 self-`Call`. In that
mode: NO S3a inlining, NO S3d native targets, NO calls to any other function
(`Call`/`CallOnly` to non-self -> reject); the S3b self-tail backedge is still
admitted (unwind-converted). Everything else is the standard Tier-1/Tier-2
admitted set. Mutual recursion is increment 2: the machinery generalizes (spill
records are module-level ips, so partner functions in the same module need no
extra identity), but every participant must be unwind-mode-compiled and the
validation doubles -- deliberately deferred.

### Backstop + demotion

Budget unwinds are NORMAL operation (like loop yields) -- not counted. A
NON-budget unwind (spec-miss / raise: `consumed < burst`) counts toward the
existing `JIT_DEOPT_DEMOTE_THRESHOLD`; a float-heavy recursion that
guard-misses every burst is demoted to interpreter_only exactly like a
thrashing leaf.

### What stays out (documented non-changes)

- Leaves keep the shipped deopt-RE-RUN model (proven; re-run of a non-recursive
  pure leaf cannot re-enter itself). Unifying leaves onto unwind-resume is a
  possible follow-on simplification, not part of this increment.
- Tier-2 fixnum fast paths still classify a Y operand as non-specializable
  (falls to `shim_bif2`); inline Y-operand loads (load `y_len`, index
  `y_regs[y_len-1-i]`) are a follow-on perf increment -- fib's hot `+` pays the
  shim in increment 1.
- The `catch`/`try` ops remain unadmitted, so no `catch_stack` interaction
  exists inside a region; a raise unwinds to the reconstructed interp stack and
  propagates to OUTER catch frames exactly as interpreted code would.

## LANDED (2026-07-02): increment 1 -- non-tail self-recursion, unwind-to-interp

The Shape-1 spec above is IMPLEMENTED behind `unsafe-jit` on
`perf/jit-recursion-unwind`. `fib`/`factorial` and the non-tail-recursion class
now JIT-compile and run native, unwinding to the interpreter on budget/burst
exhaustion, spec-miss, or raise -- no more `interpreter_only` fallback for
non-tail self-recursion.

**What landed, per component:**

- `dreamvm-interp`: `UnwoundFrame { resume_ip, y_frame }` +
  `LeafJitOutcome::Unwound { frames }` (innermost-first); the
  `reconstruct_unwind_and_resume` helper + a private `UnwindEntry` (Call /
  TailCall / CallExt); Unwound arms at all three hook sites (`op_call`,
  `op_call_only`, `op_call_ext_user_module_fallback`). The yield-vs-continue
  decision is gated on `self.preemptible` (a non-preemptible `call_function`
  slot drives to completion; a preemptible scheduler slot yields at a spent
  budget and resumes at the innermost `resume_ip`).
- `frame.rs`: `JITFRAME_UNWIND = 5`, `JITFRAME_BAIL = 6`.
- `shims.rs`: `ShimCtx.unwind: *mut Vec<UnwoundFrame>` + `shim_spill_frame`
  (MOVES the top `len` Y slots out with `ptr::read` + nil-write -- no clone/drop
  -- pushes an `UnwoundFrame`, decrements `y_len`). Safe stub for the non-unsafe
  build.
- `compiler.rs`: recursion-mode detection (`head_has_self_call`) + admission
  (`recursion_admit`, which also produces the verified per-instruction Y-depth
  used as the compile-time spill `len`); recursion codegen (per-instruction cold
  unwind blocks shadowing `deopt_block`; the reduction-charged native self-call
  with budget-spent + callee-unwound spills; FuncInfo->unwind; end-of-function
  `JITFRAME_BAIL`); `CompiledFunction.recursive`; the `try_call` burst clamp
  (`JIT_RECURSION_BURST` = 2048, env `DREAM_JIT_RECURSION_BURST`) with
  non-budget-unwind demotion + defensive BAIL handling (mark interpreter_only
  FIRST, then re-run); `execute_jit` UNWIND (reclaim exception, take the buffer)
  + BAIL arms; the Y-register BIF-operand relaxation (`materialize_two/one` spill
  a Y source via `move_y_x`; pdict + comparison restrictions kept).

**Validation (all four gate parts GREEN):**

1. Differential: `fib(0..=32)`, `factorial(20)` (bignum), a self-recursive
   list-walker, `rec_raise` (deep `badarith` -- exception class/reason AND
   stacktrace match), and `rec_hold` (heap term held in Y) all match the pure
   interpreter, both via standalone `run_or_interpret`
   (`tests/compile_and_run.rs`) and UNDER THE LIVE HOOK (`tests/recursion_live.rs`
   -- `call_function` with the real `LeafJitHook`, so the deep runs actually
   unwind + reconstruct thousands of times).
2. Fairness: `tests/recursion_fairness.rs` drives a real preemptible `Dispatcher`
   slot loop on a tiny budget; deep `fib(26)` yields 20+ times and resumes to the
   exact result, and `rec_hold` survives across many yield/resume slots.
3. GC-survival: the heap term in `rec_hold`'s Y frame survives every spill +
   reconstruction (rooted in the process `y_stack` before any dispatch-boundary
   GC by construction). Physical forced-GC over the moving collector is left to
   the full-scheduler path.
4. Live-hook regression: `cranelift_leaf_jit_runs_a_leaf_and_declines_a_non_leaf`
   (the test the prior re-run attempt SIGABRT'd on) passes -- a self-recursive
   function under the live hook unwinds cleanly, no loop/crash.

**Deviations from the spec (all scoping the increment tighter, each sound):**

- `CallOnly` (a self-TAIL call) is REJECTED in recursion mode, not admitted. A
  function mixing non-tail and tail self-calls is exotic (no natural example
  found) and falls back to the interpreter -- sound, just not accelerated. The
  spec's "backedge unwind" is deferred with mutual recursion (increment 2).
- `Trim` is rejected in recursion mode (its Y-depth effect is unmodelled by the
  JIT's no-op `Trim` lowering); such a function falls back to the interpreter.
  `fib`/`factorial` do not `Trim`.
- The `shim_allocate` slab-full DEPTH cap (>256 Y slots deep) unwinds with budget
  remaining, so it counts as a non-budget unwind toward demotion. A recursion
  that allocates > 256 Y frames deep is therefore demoted to interpreter_only
  after a few hits -- a perf policy, not a correctness issue (the interpreter is
  always a correct executor). `fib`/`factorial` use 0-1 Y slots per frame.

**Noted along the way (outside this lane's scope):**

- `Trim` is a NO-OP in the leaf JIT codegen (`emit_instrs`) but LOWERS `y_top` in
  the interpreter (`op_trim`). For a leaf that both `Trim`s and later reads a Y
  register through a shim, the JIT `y_len` would diverge from the interpreter's
  `y_top`. Leaf functions rarely `Trim`, so this is latent, but it is a real
  pre-existing mismatch worth a dedicated check before `unsafe-jit` graduates
  from opt-in.

**Integration updates (2026-07-02, batch merge):**

- The Trim mismatch noted above is now CLOSED: `unsupported_name` rejects `Trim`
  (`Trim-y-renumber`) so a trimming region stays interpreter-only, with a
  regression test pinning the minimal diverging shape (`allocate 2; trim 1;
  move Y0->X0`). Landed in the same batch as this increment because the window
  widened exactly when Y-reg BIF operands became compilable.
- **Gate part 4 (perf, MEASURED on the quiet-box batch A/B):** `fib(32)` median
  657ms (pre-batch JIT, neutral-vs-interp) -> **418ms post-batch = 1.57x**, with
  the interpreter path unchanged (632 -> 626) and NO regression band anywhere in
  the batch sweep (pingpong/gs_pingpong/gc_stress/parscale all hold or improve).
  All four gate parts are now green; increment 1 is COMPLETE and merged.
- Known headroom for the next increments: fib's Y-operand `+` still routes
  through `shim_bif2` (the Tier-2 Y-operand inline load is the queued follow-on
  in `investigate-later.md`), and each burst pays the unwind/reconstruct cadence
  (burst = 2048, env-tunable -- not yet swept). Increment 2 remains
  mutual/general recursion (multi-function unwind; the machinery generalizes --
  spill records are module-level ips).

**Increment 1b (2026-07-02, same evening): Tier-2 Y-operand inline loads.**
The queued follow-on landed: `classify_fixnum_operand` now classifies a
Y-register (`FixnumOperand::YReg`), and `fixnum_operand_value` loads its tagged
word inline -- `y_len` from the frame, a bounds fence (`i < y_len`, deopt on
violation: loader-accepted BEAM never reads outside the live frame, but an
underflowing top-relative index would be an out-of-slab load, so the branch is
the sound fence), then `y_regs[y_len-1-i]` and the same fixnum guard as X. This
removes `shim_bif2` from the body-recursion accumulation op (fib's `+` of the
Y-saved intermediate). Measured (quiet box, 9-round interleaved): **fib(32)
JIT 418 -> 274ms median = 1.53x on top of the batch; cumulative 657 -> 274 =
2.4x from the morning's recursion-cliff-neutral state.** Guard-miss edge pinned
by `tier2_y_operand_add_matches_interpreter_and_deopts_on_float` (float in Y ->
deopt -> interp float add) plus the i61 promotion edge. Remaining headroom: increment 2 (mutual recursion).

**Burst cadence SWEPT + default retuned (same evening):** fib(32) at
DREAM_JIT_RECURSION_BURST 512/2048/8192/32768 = 336/280/268/264ms median. The
8192-vs-32768 convergence exposes the mechanics: the effective burst is
`min(fcalls, BURST)` and a slot's fcalls <= 4000, so any cap >= the slot
budget yields exactly ONE unwind cycle per slot, while the shipped 2048 forced
TWO. Default moved 2048 -> 4096 (the tightest cap with one-cycle-per-slot;
fairness unchanged -- the clamp never exceeds remaining fcalls). Verified
266 -> 257ms median on the rebuilt default. fib cumulative for the day:
657 -> 257 = 2.56x.

## Increment 2 spec (2026-07-02): MUTUAL recursion -- the SCC extension

Increment 1 deliberately restricted recursion mode to SELF-calls. The unwind
machinery already generalizes -- spill records carry MODULE-LEVEL resume ips
and the interp reconstruction never assumes one function -- so mutual
recursion (`odd/even`, `parse_expr/parse_term`) is an ADMISSION + BATCH-COMPILE
extension, not new deopt machinery.

### Admission: the recursion SCC

From a head H (module M), walk the local call graph over non-tail `Call`
targets. Accept iff the reachable set S = {H, F1..Fk} is CLOSED (every `Call`
in every member targets a member -- self-calls included) and every member
individually passes `recursion_admit` generalized: per-member verified static
Y-depths; `CallOnly`/`Trim`/non-Tier-set ops reject the WHOLE set; every
member must live in M (cross-module rejects). Practical bound: cap |S| (e.g.
8) -- real mutual recursion is 2-3 functions; a giant SCC stays interpreted.
The existing `head_has_self_call` detection becomes "head participates in a
local recursion SCC" (a self-call is the |S|=1 case -- increment 1 falls out
as a special case, do NOT keep two code paths).

### Batch compile: declare-all-then-define-each

`compile_function` on any member compiles the WHOLE SCC into the shared
JITModule: declare every member's FuncId first, then define each body --
call sites to members lower exactly like increment 1's self-call
(reduction-charged, budget-spent -> unwind at the call ip, callee status
!= OK -> spill own frame at call ip+1, propagate). This is the
declare-then-define shape the S3d cross-batch spike proved. Cache: every
member lands in the JitCache marked `recursive: true` (any member can be a
future entry point); the ENTRY member's CompiledFunction owns the others
(the `_native_callees` ownership pattern) so pinned literals outlive the
code. Demotion/backstop: demoting one member must demote the SET (a compiled
member calling a demoted member would native-call a stale FuncId -- simplest:
the deopt counter keys on the entry MFA and demotion marks every member
interpreter_only).

### What does NOT change

The spill shim, UnwoundFrame, the interp reconstruction arms, burst clamp,
yield-vs-continue policy, the backstop mechanics -- all increment-1 machinery
-- are UNTOUCHED. Resume ips land in whichever member's body the interp
should continue in; `return_module: None` stays correct (same module).

### Validation (the same 4-part gate, mutual-shaped)

1. Differential: mutual `odd/even` (deep, alternating members), a 3-function
   cycle, an SCC with BOTH self- and cross-calls (`f -> f | g`, `g -> f`),
   and a deep mutual raise (stacktrace must interleave the members exactly as
   the interpreter's) -- standalone AND live hook, both collector flips.
2. Fairness: deep mutual recursion yields and resumes across slots to the
   exact result (the recursion_fairness harness, mutual fixture).
3. GC-survival: a mutual recursion holding heap terms in BOTH members' Y
   frames across yield/resume boundaries under the moving collector.
4. Perf A/B: mutual odd/even at realistic N vs interp -- net win, NO
   regression band; fib must HOLD (the |S|=1 special case must not regress).

New fixtures: `rec_mutual.erl` (odd/even + a heap-holding variant +
a deep-raise variant), compiled against the pinned OTP, force-added.

## LANDED (2026-07-02): increment 2 -- mutual recursion (the SCC extension)

Implemented behind `unsafe-jit` on `perf/jit-mutual-recursion`. A head that
participates in a closed local recursion SCC now batch-compiles the WHOLE set;
`|S|=1` self-recursion falls out of the same code path (no self-only branch left
behind). NO change to the increment-1 deopt machinery (spill shim, `UnwoundFrame`,
the interp reconstruction arms, burst clamp, yield-vs-continue, the backstop) --
this was compiler-crate admission + batch-compile + cache/demotion work exactly as
the spec scoped it.

**What landed, per component (all `dreamvm-jit-cranelift`):**

- Detection + admission UNIFIED (`recursion_scc`): BFS the local call graph over
  NON-tail `Call` edges from the head; accept iff the reachable set `S` is closed,
  same-module, `|S| <= 8`, the head is ON a cycle, and every member passes the
  generalized `recursion_admit` (per-member verified Y-depth; a `Call` to a
  non-member / a `CallOnly` / a `Trim` / any non-Tier op rejects the WHOLE set).
  `head_has_self_call` is gone; the depth-1 self-`Call` is the `|S|=1` case.
  Requiring the head on a cycle keeps a plain acyclic helper call out of
  recursion mode (the inline/native path serves it better).
- `RecursionCtx` generalized from a single `self_func_id` to a shared
  `Arc<HashMap<label -> (FuncId, arity)>>` member map + per-member `base_ip`; the
  emit-time `Call` handler lowers a member-call to a native call to that member's
  `FuncId` (self-recursion is the singleton map). The reduction charge reads the
  member's own `iter_cost` (via `self_loop.iter_cost`).
- Batch compile (`compile_scc`, built on a new `emit_body` split out of
  `compile_one` + a `declare_main` helper): declare EVERY member's `FuncId`
  first, define each body against the shared member map, finalize ONCE, fetch
  every code ptr. Each member owns its own pinned literals and gets its OWN cache
  entry (`insert_compiled_with_siblings` drains the siblings the entry carries in
  `_native_callees`), so every member's literals stay alive while any member's
  code can run, a direct sibling call finds compiled code (no recompile / no
  `jit_*` name collision), and `CompiledFunction.scc_group` (the whole set,
  entry-first) lets the hook demote the set ATOMICALLY.
- Set-wide demotion + BAIL (`demote_recursion_set`): the deopt backstop counter
  keys on the SCC entry (`scc_group[0]`) so every member shares one counter, and
  a demotion (or the defensive `JITFRAME_BAIL`) removes + marks EVERY member
  interpreter_only together -- a compiled member can never native-call a demoted
  member's freed code. `scc_group` empty => the increment-1 single-key path.
- New fixture `rec_mutual.erl` (`ev/od` pure-cross, `ta/tb/tc` 3-cycle, `mf/mg`
  fib-like mixed self+cross with Y-saves, `hev/hod` heap-in-Y, `rev/rod` deep
  raise), compiled against the pinned OTP 29.0.1 and force-added.

**Validation (all four gate parts GREEN, both collector flips):**

1. Differential: every `rec_mutual` shape matches the pure interpreter across
   shallow + deep N, standalone (`tests/compile_and_run.rs`) AND under the LIVE
   hook (`tests/recursion_live.rs`, extended) -- including a direct call to a
   NON-head member (`od`), the deep mutual raise's exception class/reason AND
   interleaved `rev`/`rod` stacktrace, run under default AND
   `dreamvm-term/unsafe-arena` (the moving collector).
2. Fairness: `tests/recursion_fairness.rs` (extended) drives deep `ev(300)` on a
   tiny preemptible budget -- 18 yields, resumes to the exact result.
3. GC-survival: `hev/hod` holds a heap tuple in BOTH members' Y frames across
   every spill + reconstruction and every yield/resume slot boundary, intact
   under the moving collector.
4. Perf (indicative, `tests/recursion_perf.rs`, release quiet-ish box): mutual
   `ev(4000)` interp 458us -> JIT 294us = **1.56x**; `fib(30)` (the `|S|=1` path
   through the generalized code) interp 270ms -> JIT 86ms = **3.15x**, no
   regression vs increment 1. Final quiet-box A/B is the orchestrator's.

**Deviations from the spec (each sound, scoping tighter):**

- An acyclic member reachable from the head but not itself on a cycle is still
  pulled into the SCC and compiled in recursion mode (it just has no self/back
  edge); `|S| <= 8` bounds it. A head that merely CALLS a recursive pair without
  being on the cycle stays interpreter-only (recursion mode needs the head on a
  cycle) -- sound, just not accelerated.
- `CallOnly` / `Trim` remain rejected inside recursion mode (inherited from
  increment 1), so a member mixing tail and non-tail recursion falls the whole
  SCC back to the interpreter.

## FIXED (#148): the recursion-mode reduction-accounting cliff

Increments 1/2 validated recursion mode on VALUE, exception, GC-survival, and
fairness -- but NOT on reduction COUNT, and there it diverged from the
interpreter. Recursion mode alone kept `charge = false` (per-block CFG-exact
charging OFF) and instead charged a flat `iter_cost` (the whole-body
`StandardCost` sum) at every native member-call -- the EXACT discredited
whole-body charge the #207 CFG-aware fix had already removed from the S3b loop
path, still live for non-tail recursion. Two failures fell out of that one
choice:

- a recursive activation OVER-charged (the flat body sum billed a multi-call /
  branchy body's un-taken work), the divergence COMPOUNDING per activation;
- a base-case activation (no member-call) charged ZERO reductions -- the flat
  charge only fired at a call site, so a recursion dominated by base-case leaves
  under-charged massively (measured: `fib(0)` = 0 JIT reductions vs 4 interp).

Reductions are BEAM-observable (`process_info(P, reductions)`,
`statistics(reductions)`, scheduler-fairness cadence), so a process routing
identical code through the JIT vs the interpreter reported different reduction
counts -- a BEAM-compat break, and the one dimension of recursion mode with no
differential test.

**Fix (byte-for-byte with the S3b loop path):** route recursion mode through the
same per-block CFG-exact charge as every other JIT path (`charge = true`
unconditionally). Each activation decrements `frame.fcalls` by the
`StandardCost` of the instructions on its TAKEN path -- the self/member `Call`
(cost 1) included -- and the member-call site merely CHECKS the
already-decremented budget for the unwind (mirroring the `CallOnly` backedge).
Because the interpreter charges the same per-instruction cost and yields the
same way (`fcalls <= 0` at an instruction boundary, resuming at -- and
re-charging -- that instruction), a recursion that completes natively in one
burst consumes EXACTLY the interpreter's reductions. The dead flat `iter_cost`
(`SelfLoop.iter_cost`) was deleted.

**Proof:** `tests/reduction_accounting.rs::jit_recursion_charges_same_reductions_as_interpreter`
runs `fib`/`factorial` fixtures through the interpreter `Dispatcher` and
`execute_jit` at native-completing depths and asserts identical reductions +
value. It FAILS before the fix (`fib(0)` 0 vs 4; `facto(15)` over-charged) and
passes after; the equivalence-65 + `recursion_live` + `recursion_fairness`
suites stay green (value / exception / GC-survival / yield behaviour unchanged).
Across-yield totals now match to a bounded +/-1-per-yield boundary artifact
(the JIT checks the budget only at call sites, the interpreter at every
instruction), versus the old unbounded, N-growing over-charge. This closes the
last recursion-mode JIT-vs-interpreter divergence, de-risking the `unsafe-jit`
default-on decision on the correctness axis.
