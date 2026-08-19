# JIT admission policy: stop the net-loss on recursion/loop workloads

> **SUPERSEDED (2026-07-18): the "JIT was a net loss / ~2.4x net loss"
> premise this document responds to was a BENCHMARK HARNESS CONFOUND, not a real
> JIT property.** The s3a/s3d/s3dab/live_jit seam benches drove the JIT through
> per-iteration `call_function`, which deep-cloned the module every call and,
> after the per-VM epoch change (`5a4dcad04`, 2026-07-13), forced a full
> Cranelift recompile every iteration, so the JIT leg measured compile cost,
> not execution. With the shared-`Arc` + stable-epoch harness fix, the JIT is a
> net WIN on these shapes (single-host; formal re-baseline owed). The net-loss
> framing here does not stand; see `benches/live_jit.rs`'s superseded note for
> the mechanism.

> **ANSWERED (2026-08-19) for the remaining open question, the body-size
> floor.** The tail of this file says "no body-size floor was needed... if a
> future workload surfaces it, the floor is the mechanism to add." A workload
> surfaced: repeated `compile:forms/2` with a `code:load_binary/3` between
> compiles, where the JIT costs +66.3% instructions against an admission-off
> control in the same binary. A floor is still not the mechanism. Remove the
> interleaved load and the identical admission on the identical functions costs
> +2.1%; the 31.7x difference is `sync_epoch` clearing the whole cache on a
> VM-global code-load epoch that every module publication bumps. Raising
> `JIT_HOTNESS_THRESHOLD` reduces the loss only by admitting less, reaching the
> interpreter floor at 512 with zero functions compiled, and costs 16.0% on the
> same workload without the load. The admission lever is closed; the open work
> is scoped invalidation. See
> [jit-admission-and-invalidation-2026-08-19.md](../runs/jit-admission-and-invalidation-2026-08-19.md).

- **Lever**: make the leaf JIT never SLOWER than the interpreter floor on shapes
  it cannot help (recursion, loops), so `unsafe-jit` is a strict win-or-neutral.
- **Branch**: `perf/jit-policy`
- **Status (2026-07-01): RESOLVED (part A).** The net-loss is eliminated: every
  `perf-throughput.sh` microbench is back at the safe interp floor under
  `unsafe-jit`. Part B (the inline-vs-native policy fast-follow) is separate:
  see the tail.

## The problem (from the both-modes status.md measurement)

Running `perf-throughput.sh` safe-vs-`unsafe-jit` showed the JIT was a NET LOSS on
the classic microbenches: fib ~70x -> ~104x (~47% SLOWER), sieve ~13x -> ~23-31x,
gen_server mildly worse. Only factorial (bignum-dominated) and ring (spawn-bound)
were neutral. Enabling the JIT made real recursion/loop code slower.

## Root cause: admission OVERHEAD, not leaf-via-seam EXECUTION

The intuitive story ("recursion/loops fall onto the per-call leaf-via-seam path,
the S7 A/B's ~2.4x net loss") was WRONG for the CURRENT code. A code map + the
`erlc -S` disassembly proved it:

- A function that cannot form a region (recursion via the cycle guard; loops via
  the back-edge/`LoopRec` pre-scan) ALREADY fails `compile_function` and is marked
  `interpreter_only`. It is never compiled, never seam-executed. So there is no
  leaf-via-seam execution to lose on: fib's `fib/1` and sieve's `sieve/1` +
  `'-sieve/1-lc$^0/1-0-'/2` (the list-comprehension helper) are ALL recursive ->
  all `interpreter_only`.

- The loss was the PER-CALL ADMISSION round trip on every call to those hot
  `interpreter_only` functions. Under `unsafe-jit`, `op_call`/`op_call_only` ran
  the full `try_jit_local_leaf` prelude EVERY call (`function_at_ip` search +
  `AtomIndex` clone + `grow_x_regs_for_jit` + `Arc::clone` (atomic) + thread-local
  + `Box<dyn>` dispatch + a `RefCell` borrow + an `is_interpreter_only` `SipHash`
  lookup), only to be told "no" again. fib is pure recursion with millions of
  calls, so that prelude, paid per call, IS the ~47%.

## The fix

1. **Three-way hook outcome.** `LeafJitHook::try_call` returns `LeafJitOutcome`
   (`Ran(result)` | `NotCompiled` | `InterpreterOnly`) instead of `Option`.
   Distinguishing "cold, ask again" from "never compiles, stop asking" is the
   whole point.

2. **Interp-side skip cache.** Call sites the JIT has declared `InterpreterOnly`
   are recorded so `op_call`/`op_call_only`/`op_call_ext` consult it BEFORE the
   prelude, so a confirmed never-JIT callee pays one lookup per call instead of
   the whole round trip. Behaviourally safe by construction: skipping the JIT
   just runs the interpreter, so even a stale/colliding entry only denies an
   optimisation, never changes a result. **(SUPERSEDED 2026-07-02: this was
   originally a thread-local `RefCell<HashSet<(module_ptr, ip)>>`; now a per-module
   `DreamModule::jit_skip` `OnceLock<Arc<[AtomicBool]>>` bitmap: the per-call
   check is a single relaxed atomic load, no thread-local, no hash. See
   `experiments/jit-net-win.md`.)**

3. **Fast hasher.** *(No longer applicable: the skip-bitmap has no hash.)* When
   the skip cache was a hashed set, the `(module_ptr, ip)` probe's default
   `SipHash` was itself a measurable per-call residual on the recursion spine (fib
   landed ~80x, not ~70x, with `SipHash`), closed by an inlined FxHash-style hasher.
   The 2026-07-02 bitmap replaced the whole hashed set with an IP-indexed atomic
   array, so both the hasher and the hash are gone.

No body-size floor was needed: the disassembly confirmed nothing in fib/sieve is
compiled at all (all recursive), so "a tiny leaf JIT'd + seam-called" (the other
theoretical net-loss source) does not manifest on these benches. If a future
workload surfaces it, the floor is the mechanism to add.

## Validation

`perf-throughput.sh` safe-vs-`unsafe-jit`, best-of-2, release, quiet host:

  workload   | safe floor | unsafe PRE-fix | unsafe FIXED (skip+fxhash)
  -----------+------------+----------------+---------------------------
  fib        | ~70x       | ~104x          | 69-74x  (at floor)
  sieve      | ~13-18x    | ~23-31x        | 13-19x  (at floor)
  gen_server | ~12x       | ~12-15x        | 11-13x  (at floor)
  ring       | ~130x      | ~100-146x      | ~99-140x (neutral, noisy)
  factorial  | 0.34x      | 0.36x          | 0.34x

Enabling `unsafe-jit` is now win-or-neutral on every microbench, never a loss.
Correctness: the interp-vs-JIT equivalence suite (which now pins the
`NotCompiled` -> `InterpreterOnly` transition) is green; `perf-throughput`'s own
DREAM-vs-C-BEAM result diff matched on every workload (no divergence).

> **SCOPE CORRECTION (2026-07-02, `experiments/jit-net-win.md`):** "every
> microbench" here means the COMPUTE proxies (factorial/fib/sieve/ring/gen_server
> compute). It did NOT cover the MESSAGE-PASSING app path: that was A/B'd
> separately and the JIT is ~2% SLOWER there on `gen_server:call`/`pingpong`
> (min-of-3; a single noisy run showed a misleading -17%). The compute WIN is
> large and robust (parscale 1.63x). So `unsafe-jit` is not yet strictly
> win-or-neutral EVERYWHERE: settling the small message-passing delta needs a
> quiet-host A/B. See `jit-net-win.md` for the full default-on picture.

## Part B: inline-vs-native policy fast-follow (SEPARATE, not yet done)

The `branches.md` debt marker: the shipped `>=2x -> native-call` callee rule
(`plan_native_targets`, `count < 2 -> skip`) is runtime-suboptimal: the JIT
agent's region A/B measured inline beating native-call ~10% at every realistic
size. Corrected policy: inline-when-it-fits + native-call ONLY as the
over-budget/recursion code-size safety valve, coupled with a raised default
`S3_INLINE_BUDGET` (currently 256), measured on a MULTI-hot-function workload (the
tight-loop microbench overstates inline by amortising compile-time + i-cache
pressure). This improves the WIN case, not the net-loss, and needs a region-shaped
benchmark none of the `perf-throughput` microbenches provide, so it rides with
S3b (which exercises real regions), not this branch.
