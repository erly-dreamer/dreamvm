# Deep recursion: yield-state Arc churn (R1b) + a reliable native-stack guard, 2026-07-10

Lane R. Two levers sharing the `NativeRecursionYieldState` / leaf-JIT-hook
mechanism: R1b (per-yield `Arc` churn), then the "red-zone" deep-recursion work.
The second lever turned out to be a CRASH, not the slowdown the brief assumed --
see "The cliff is a crash" below.

## R1b -- own the continuation-site metadata on the process, not per yield (LANDED)

The parked `NativeRecursionYieldState` carried an `Arc<[NativeRecursionSite]>`
that `execute_jit` cloned on EVERY budget-boundary yield and dropped on the next
resume/materialize -- an interlocked refcount RMW per yield for the same
immutable per-SCC array (the `drop(NativeRecursionYieldState)` row the
`yield-state-pooling-2026-07-09.md` study isolated). The metadata is consumed
ONLY by `materialize_native_recursion`, never by native re-entry.

Fix: move the `Arc` onto the process-owned `NativeRecursionContinuation` --
attached ONCE by `try_call` on the initial entry (its cache clone, moved not
re-cloned), carried through the `NativeRecursionYield` outcome, MOVED across
every re-park. `execute_jit` no longer takes `native_sites` and stores none on
the per-yield state; the hot yield/resume cycle does zero `Arc` refcount
traffic. Materialize stays thread-independent -- the metadata travels with the
process, so a migrated process does not depend on the local thread's JIT cache
(the reason the metadata cannot simply be re-derived from the cache at resume).

Gauge (release cli binary, `perf stat instructions:u`, min of 3, boot-included):

| workload | main baseline | R1b | delta |
| --- | ---: | ---: | ---: |
| fib(37) | 3,531,092,373 | 3,530,918,780 | -173,593 (-0.005%) |
| rec_mutual:mf(40) | 15,203,330,341 | 15,203,299,585 | -30,756 (-0.0002%) |

Deterministic and in the right direction (the removed per-yield RMWs), but
single-threaded the magnitude is below noise -- exactly what the R1 study
predicted: the cost is a cycle-level interlocked-RMW penalty that only shows
under multi-scheduler cache-line contention, not instructions on an idle box.
The durable wins are (a) removing that contention-sensitive churn and (b) a
data-model simplification (the SCC continuation table is owned once, not
duplicated per budget boundary). `compile_and_run` (44), `equivalence` (75),
`reduction_accounting` (5), `recursion_fairness` (1) all green.

MEASUREMENT NOTE / hazard: the `dreamvm run` binary is built by `dreamvm-cli`
(the leaf JIT is an OPTIONAL dep there, `unsafe-jit` default-on) -- NOT
`-p dreamvm` (where the JIT is a TEST-ONLY dev-dep, so that binary has no JIT).
A stretch of this lane measured `-p dreamvm --features unsafe-jit` builds against
a stale `dream-slot-3-disk/release/dreamvm` and compared two copies of the same
binary. Build the measurement binary with `cargo build --release -p dreamvm-cli`
and trust the path `cargo --message-format=json` reports. Also: the worktree's
`.cargo/config.toml` lost its `[build] target-dir` mid-session (target reverted
from `dream-slot-3-disk` to `slot-3/target`); `bash scripts/init-worktree-cargo.sh`
restores it.

## The cliff is a CRASH, and the red-zone guard was dead on the main thread

The brief framed the sieve N>9000 row as a SLOWDOWN (guard defers to interpreter,
interpreter is slow: 38ms -> 516ms). On the `dreamvm run` CLI main thread it is a
CRASH: `sieve:run/1` aborts with a native stack overflow at N>=10000 (N=8000 and
N=9000 complete; N=10000/12000/16000 SIGABRT).

Root cause of the crash: the lane-D red-zone guard (`native_stack_headroom_low`)
uses `stacker::remaining_stack()`, which MISREPORTS on the process main thread --
it returns a large "plenty left" value even as the stack fills, so the byte check
never fires and the `execute_jit -> call_function -> dispatch_loop -> run_slot ->
try_jit_local_leaf -> try_call -> execute_jit` bounce (~6 KiB/level, confirmed by
gdb; frame #1 is a full `DreamModule::clone` per level) overflows. The guard is
only effective on SPAWNED worker threads, where `remaining_stack()` works -- which
is exactly why lane D's overflow regression (a spawned 8 MiB thread) passed while
the CLI crashed. Setting `DREAM_JIT_STACK_RED_ZONE` up to 4 MiB did not help,
confirming the byte check never fires on the main thread.

## Fix: a reliable bounce-depth guard (LANDED)

Add a stack-size-agnostic backstop: a thread-local counter, bracketed by an RAII
`NativeBounceGuard` around each native run entered through the leaf-JIT hook,
tracks the bounce depth directly. `native_stack_headroom_low` defers to the
interpreter past a conservative cap (`DREAM_JIT_NATIVE_RECURSION_CAP`, default
512 levels ~= 3 MiB at ~6 KiB/level, safe on the smallest 8 MiB stack -- even a
fat 12 KiB/level bounce fits in ~6 MiB). It holds on the main thread, the 16 MiB
worker, and a `ulimit`-clamped stack alike. The precise byte check is kept as a
secondary tightening where `remaining_stack()` works; whichever fires first wins.

This makes the recursion COMPLETE (no crash) but does NOT flatten the perf cliff:
past the cap the deep tail runs interpreted. It is the CORRECTNESS FLOOR the
brief's proof (a) demands, not the "stays native" perf goal (which needs the
codegen work in "Not done / follow-up" below).

Verification (release cli, `perf stat`, box not quiet):

| N | primes (== pi(N), == OTP) | ins | wall |
| ---: | ---: | ---: | ---: |
| 8000 | 1007 | 347.5M | 0.039s |
| 12000 | 1438 | 5.01B | 0.286s |
| 16000 | 1862 | 7.23B | 0.365s |
| 100000 | 9592 | -- | (completes) |

The N=8000->12000 instruction ratio is still ~14x (the cliff is intact as a
slowdown), but nothing crashes and every count byte-matches OTP.

Proof status:
- (a) release overflow regression `sieve_stack_overflow` GREEN; failing-first
  reconfirmed on the CLI (`DREAM_JIT_STACK_RED_ZONE=0` aborts, default returns
  pi(N)). On the 8 MiB spawned test thread the depth counter (512) now trips
  BEFORE the byte check (~1250 levels), so that test exercises the new guard.
- (b) sieve byte-matches OTP at N=16000 (1862) and N=100000 (9592), plus 10000/
  12000 (1229/1438).
- (c) `recursion_fairness` + `reduction_accounting` unchanged -- the guard only
  changes WHEN a callee defers to the interpreter (an already result- and
  reduction-preserving path); it charges no reductions of its own.
- (d) `DREAM_JIT_STACK_RED_ZONE=0` now makes the WHOLE guard inert (BOTH the byte
  check and the depth counter), preserving the overflow test's guard-off arm.
  `DREAM_JIT_NATIVE_RECURSION_CAP` tunes the cap independently (0 is NOT special;
  set the red zone to 0 to disable).

## Not done / the follow-up that flattens the cliff (Beta)

The brief's "stays native between spills" goal requires the sieve recursion to
run NATIVE + burst-bounded (native self-calls unwind to the interpreter at the
burst boundary, reconstruct, re-enter native -- the shape fib/mutual already
use), instead of the `call_function` bounce. Diagnosed precisely why it does not
today (via a `recursion_admit` reject-reason probe):

- `sieve/1` (`[P | sieve([X || X <- Rest, X rem P =/= 0])]`) is REJECTED from the
  native-recursion path (`recursion_scc` -> `recursion_admit`) for TWO reasons:
  1. `GetList-YReg`: `get_list {x,0},{y,0},{x,0}` writes the head `P` to Y0 (P is
     live across the recursive call, for the final `[P | result]` cons).
     Recursion-mode codegen can't write a `GetList` result to a Y slot today.
  2. A non-member `Call` to the list-comprehension helper
     `-sieve/1-lc$^0/1-0-/2` -- recursion-mode admission rejects any non-member
     call-out.
  So `sieve/1` compiles as a LEAF whose self-`Call` lowers as the bouncing
  `call_function` call-out.

- Flattening requires recursion-mode codegen to support (i) `GetList` with a
  Y-register destination (spill via a scratch X + `move_x_y`, the pattern
  `GcBif2` already uses for Y sources) and (ii) a non-member native call-out
  mid-recursion (the helper), with correct unwind/deopt at both. That is a real,
  byte-match-critical codegen feature across `recursion_admit` + `emit_body`, not
  a safe drive-by -- deliberately deferred rather than rushed under the
  no-BEAM-divergence bar. GOOD NEWS for whoever picks it up: `emit_body` already
  routes an unresolved `CallExtOnly` (e.g. the comprehension's cold
  `erlang:error(bad_generator)` tail) to the recursion `deopt_block`, so the cold
  error branches are already handled; the work is the two hot-path shapes above.

- The ~6 KiB/level bounce cost is itself dominated by a full `DreamModule::clone`
  per `call_function` re-entry (`Dispatcher::new`, the `None => Arc::new(module.clone())`
  arm). Eliminating that clone (pass an `Arc<DreamModule>` through `call_function`
  instead of `&DreamModule`) would shrink both the per-level stack footprint (a
  bigger red-zone budget / higher safe cap) AND the interpreter-tail CPU. It is a
  `call_function`-wide change (touches every call_function caller), out of this
  lane's scope, but the highest-leverage single follow-up for this row.

## Integration risks

- `dreamvm-interp` is a shared crate (R1b touches the `NativeRecursionYieldState`
  / `NativeRecursionContinuation` / `LeafJitOutcome::NativeRecursionYield`
  shapes). `cargo test --workspace --no-run` compiles clean.
- No new deps. No env default changes beyond the additive
  `DREAM_JIT_NATIVE_RECURSION_CAP`.
- The guard's RAII bracket adds one thread-local `Cell` inc/dec per native run
  entered through the hook. On the recursion rows this is per burst (not per
  level) -- negligible; fib/mutual counters moved only by the R1b delta above.
