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
