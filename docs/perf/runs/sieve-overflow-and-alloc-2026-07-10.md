# sieve: native-stack overflow FIX + alloc/GC row leads, 2026-07-10

Lane D. Two deliverables against the `sieve:run/1` row: (1) the FIX-NOW
native-stack overflow (a crashing VM where OTP degrades gracefully), and (2)
the allocation/GC row leads from `macro-profiles-2026-07-10.md`.

## Part 1 -- the stack overflow (FIXED)

### Symptom

`dreamvm run sieve.beam sieve:run/1 N` aborts with `thread 'main' has overflowed
its stack` between N=9500 (safe) and N=10000 (crash) on the 8 MiB main thread.
OTP handles the same input trivially. `resilience.md` rules this out.

### Root cause (the ACTUAL stack, not a guess)

A gdb backtrace of the crashing run shows the overflow is NOT a data-structure
traversal (not Drop, not GC tracing -- the cons Drop and GC reclaim are already
iterative). It is a native-recursion cycle through the leaf-JIT re-entry, ~1400
levels deep, repeating this 8-frame unit:

```
execute_jit                          (JIT-compiled sieve/1 body)
call_function                        (its non-tail recursive sieve(...) call)
dispatch_loop
run_slot
try_jit_local_leaf
with_leaf_jit_hook / LocalKey::with
try_call
execute_jit                          (next recursion level -> repeat)
...
run_scheduled -> main
```

`sieve/1` is `[P | sieve([X || X <- Rest, X rem P =/= 0])]` -- a NON-TAIL
self-recursion whose result is consed. That is not a fused-recursion shape, so
the JIT lowers the recursive call as a generic `call_function` call-out rather
than a native `FuncId` self-call. The `JIT_RECURSION_BURST` clamp (4096) bounds
machine-stack depth only for FUSED recursion (native self-calls charged >= 1
reduction each). This call-out bounce has NO such clamp: each BEAM level costs
~6 KiB of native frames, and the process's reduction budget (~4000) is far more
than the ~1200 levels that exhaust an 8 MiB stack -- so the native stack dies
long before the scheduler would yield.

Contrast: the list-comprehension helper IS compiled recursion-mode (burst
clamp, lean native frames), which is why it does not overflow first even though
its input list is longer.

### Fix

A native-stack headroom guard at the leaf-JIT re-entry (`try_call` /
`try_process_call` in `dreamvm-jit-cranelift`). When
`stacker::remaining_stack()` drops below `JIT_STACK_RED_ZONE` (512 KiB), the
hook returns `LeafJitOutcome::NotCompiled`, so `op_call` falls through to the
interpreter -- which drives the recursion iteratively over its heap-allocated
`call_stack` (the BEAM Y-stack) with zero machine-stack growth, exactly as C
BEAM keeps recursion on the heap-allocated process stack. The condition is
TRANSIENT (headroom returns as the recursion unwinds), so `NotCompiled` (ask
again), not `InterpreterOnly`. Reading the REAL remaining bytes keeps the bound
correct on ANY thread stack size (8 MiB main, 16 MiB worker, a
ulimit-constrained container stack), not a baked-in depth count. `stacker` is
an optional dep pulled in only under `unsafe-jit`. Env override
`DREAM_JIT_STACK_RED_ZONE` (bytes; `0` = inert) for the lab and the test.

### Verification

* `dreamvm run sieve:run/1` guard-ON: N=10000 -> 1229, N=20000 -> 2262,
  N=50000 -> 5133, N=100000 -> 9592 primes (all == pi(N), match OTP).
* `DREAM_JIT_STACK_RED_ZONE=0` (guard inert): N=10000 still aborts (core dump)
  -- the pre-fix behaviour, so the guard is what fixes it.
* All 155 existing `--features unsafe-jit` JIT tests stay green (the
  fused-recursion unwind machinery is untouched).

### Fixture / regression test

`crates/dreamvm/tests/sieve_stack_overflow.rs` -- drives `sieve:run/1` through
`Vm::run_scheduled` (the `dreamvm run` scheduler path) at N=30000 on an 8 MiB
thread and asserts the prime count. **Reproduces ONLY in a release build**: a
debug build deopt-re-runs `sieve/1` in the interpreter (a debug-only spec-miss
path) instead of bouncing natively, so the overflow never happens. Hence a
dedicated RELEASE preflight stage in `cargo xtask preflight`
(`cargo test -p dreamvm --release --features unsafe-jit --test
sieve_stack_overflow`); the feature-gated file compiles out of the debug
workspace stages. Failing-first proven: guard-OFF (`DREAM_JIT_STACK_RED_ZONE=0`)
aborts 3/3, guard-ON passes 3/3, deterministically. Fixture is the existing
`sieve.beam` (mise OTP 29.0.1); N is a runtime arg, so nothing new to
provenance.

`scripts/perf-throughput.sh`: the crash-cap is lifted, `SIEVE_N` restored from
8000 to its intended 16000 (the size `status.md`'s row-sizing note wanted but
had to reject for the crash).

## Part 2 -- alloc/GC row leads

### Lead A (LANDED): drop-hook per-word overhead

`ForceCloseResourceDropHook::on_term_dropped` burned 2.6% of sieve cycles: the
arena collector's `reclaim_dead` consulted the hook for EVERY dead word (2 per
dead cons cell, millions) -- a `&dyn` virtual dispatch + a `Term::view()` tag
decode -- all to conclude "not a resource".

Fix: a `Repr::Resource` is ALWAYS boxed; a cons/immediate word never carries
one. Gate the hook on the word tag via the already-imported `classify_word` --
only a `ConsWord::Boxed` word reaches the hook. This matches `reclaim_dead`'s
own doc ("a boxed head fires the hook; a cons head/tail drops as a no-op"). A
pure-list workload pays zero per-word hook cost; no resource close is missed.

Counter (release, `sieve:run/1 8000`, `perf stat`, box NOT quiet ->
`instructions:u` is the deterministic verdict):

| build | instructions:u | delta |
| --- | ---: | ---: |
| before (Part-1-only) | 388.8M (388.7-389.0M, 3 reps) | -- |
| after (Lead A) | 350.5M (350.5-350.6M, 4 reps) | **-9.85%** |

The eliminated per-word `view()`+vtable is instruction-heavy but cheap-cycle, so
the wall/cycle win tracks the profile's ~2.6%; by the deterministic
`instructions:u` keep/reject metric this is a clear KEEP. Correctness:
`dreamvm-gc` (both feature modes), `dreamvm-sched` (unsafe-arena GC-close
integration), `nif_resource_lifecycle` all green (its one flaky row is a
PRE-EXISTING parallel race on a shared global counter -- fails without this
change too). Only the arena path is gated; the reference collector is untouched.

N=16000 (restored row) baseline after Lead A: ~11.80B instructions:u.

### Lead A -- why NOT the process-level flag

The brief suggested a process-level "has ever held a resource" flag as an
alternative. Rejected: resources are created at ~34 call sites across 19 files
(crypto, inet, ssl, file, zlib, counters, prim_buffer, prim_tty, trace, nif,
...) and also enter a heap via message `deep_copy` and ETS reads -- there is no
single clean choke point. Missing one entry point leaves the flag false and
SKIPS the resource close (an fd/memory leak) -- the exact correctness regression
the brief warns against. The boxed-word gate is strictly safe (it can only skip
words that provably cannot be resources) and captures the full list-workload
win, so it is the better landing.

### Lead B (REPORT ONLY): `tagged::view + Region::bump` = 14.8%

The profile lumps two costs. Findings:

* `Region::bump` (cons-cell allocation) is already tight. The inner
  `Slab::bump` is `#[inline]`, writes 16 raw bytes via `ptr::write`, and the
  `expose_provenance()` calls are provenance no-ops. The residual per-cell cost
  is the `Region::bump` wrapper (`slabs.last_mut()` bounds-check + the slab-roll
  branch) and the non-inlined call through the opaque `current_arena` pointer.
* BATCHING the sieve list-comprehension cons allocations is NOT small/safe: the
  filter's survivor count is unknown up front, so there is no clean N to
  reserve.
* `tagged::view` (the pervasive packed-word tag decode) is the larger and more
  structural half -- it is paid on every pattern match, GC trace step, and BIF
  arg inspection, not just allocation.

Ranked recommendation:
1. **The real lever is the type-specialization program** (R6 / the type-chunk
   `TypedReg` lanes), which lets JIT'd code skip `view()` decodes when the term
   type is statically known. This is where the 14.8% actually moves; it is a
   program, not a small tweak. Route to that lane.
2. A speculative `#[inline]` + `#[cold]`-split on `Region::bump` might shave the
   wrapper call, but the gain is uncertain and the arena code is
   provenance-sensitive -- it does NOT clear the "small AND clearly safe" bar
   for a drive-by. Left unlanded; worth a focused A/B if the alloc half is
   isolated from the `view` half in a future profile.

### Breakthrough watch

No structural reframe landed. The arena/GC path's real breakthrough is the
tag-decode elimination via carried type facts (item 1 above), already an owned
program. The cons representation itself (16-byte cells, bump arena, bulk
reclaim) is already close to the C BEAM shape; no cheaper representation
surfaced that is worth the churn pre-1.0.

## What is NOT done

* Lead B not implemented (report + recommendation only, per brief).
* The `sieve_stack_overflow` regression test guards the overflow only in a
  RELEASE build (debug deopt-re-runs and cannot reproduce). Wired as a release
  preflight stage; it still runs (as a correctness check) in debug.
* `status.md`'s sieve row-sizing note (the N=16000-rejected-for-crash rationale)
  and the row table are now stale re: the crash cap -- left for the integration
  re-baseline (the perf record is orchestrator-owned; this lane did not edit
  status.md / backlog.md / plan.md).

## Integration risks

* `Cargo.lock` gains `stacker`, `psm`, `object`, `ar_archive_writer` (additive;
  no existing version bumps).
* The new release preflight stage adds a release build of the `dreamvm` crate
  (scoped to the one test target) to `cargo xtask preflight`.
* `dreamvm-gc` is a shared crate; `cargo test --workspace --no-run` compiles
  clean and the full gc/sched/resources suites are green.
