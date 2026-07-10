# Dispatcher module clone: share the module Arc on the leaf-deopt re-run, 2026-07-10

Lane N (wave-3 #23). Lever: kill the per-call `DreamModule::clone` in the
interpreter call re-entry that lane R flagged as "frame #1" of the ~6 KiB/level
sieve native-recursion bounce.

## What the clone actually was (shape first)

The bounce lane R named --
`execute_jit -> call_function -> dispatch_loop -> run_slot -> try_jit_local_leaf
-> try_call -> execute_jit` -- reaches `call_function` via ONE edge: the
same-module leaf DEOPT arm in `execute_jit` (`compiler.rs`, the
`native_resume.is_none() && !reinterpret_on_deopt` else branch). There is no
`call_function` shim in native code (grep of `shims.rs` is empty); a leaf's
non-fused self-`Call` cannot lower natively, so the native body runs up to the
call and DEOPTS, and the deopt arm re-runs the whole function via
`call_function` -- a fresh single-call `ProcessImpl`. That fresh process has
`dispatch_module == None`, so `Dispatcher::new` took the fresh-entry arm:

    None => Arc::new(module.clone())   // full DreamModule deep-clone

`DreamModule` is `#[derive(Clone)]` over `functions: Vec<FunctionIr>`,
`instructions: Vec<Instruction>`, `label_offsets`, `metadata`, `line_map`,
`operand_type_facts`, three lazy `OnceLock<FxHashMap>` resolution indexes, and
two `select_val` Vecs. The clone re-allocates + copies every one of those, per
call. A body-recursive callee re-enters `call_function` once per BEAM level, so
the clone was paid at every recursion level (sieve: `pi(N)` levels).

## The fix

Thread the caller's SHARED `Arc<DreamModule>` (the running process's
`cur_module`, always live above the bounce) down to the re-run, so it becomes a
refcount bump instead of a deep-clone:

- `LeafJitHook::try_call` / `try_process_call` and `execute_jit` gain
  `owned_module: Option<&Arc<DreamModule>>`. The live seam
  (`try_jit_local_leaf`, `try_jit_ext_leaf`) passes `Some(&cur_module_arc)`; the
  standalone / bench entry (`run_or_interpret`) and the direct-`execute_jit`
  tests pass `None`.
- New `dreamvm_interp::call_function_shared(Arc<DreamModule>, ...)` seeds
  `process.dispatch_module = Some(arc)` before `dispatch_loop`, so
  `Dispatcher::new` takes the `Some(saved)` path (refcount bump) -- mirroring the
  scheduler's `run_loop` pre-seed. `call_function_inner` now takes the module by
  `Arc`; the public `call_function*` entries wrap `Arc::new(module.clone())`
  once (the SAME single clone they always did, just off the dispatcher hot path).
- The deopt else-arm and the recursion BAIL arm branch on `owned_module`:
  `Some` -> `call_function_shared` (refcount), `None` -> `call_function` (clone).

Behaviour is identical: same fresh-process re-run, same result, same reduction
accounting. `Option::None` keeps `run_or_interpret` (called inside criterion
`b.iter()` loops) on its cheap borrow path -- no per-iteration module clone.

## Counters (release CLI, `perf stat instructions:u`, interleaved A/B, min of 6)

Instruction counts are deterministic; a monotone delta across both sieve rows is
signal, not noise.

| row                     | before (A)    | after (B)     | delta   |
| ----------------------- | ------------: | ------------: | ------: |
| sieve:run/1 12000       | 5,008,411,176 | 4,999,853,551 | -0.17%  |
| sieve:run/1 16000       | 7,234,506,510 | 7,225,529,129 | -0.12%  |
| jit_callext_a:run/2 5M  |   752,101,579 |   752,020,301 | -0.01%  |
| fib:fib/1 35            | 1,408,874,624 | 1,408,845,641 | -0.00%  |

Broader min-of-3 sweep (same direction, within-noise elsewhere): mutual
`rec_mutual:mf/1 32` neutral, `ring:run/2 1000 50000` neutral,
`ping_pong_bench:run/1 100000` neutral. sieve 12000 cycles -0.35%, 16000 cycles
-1.55% (heap-allocation / cache traffic removed is disproportionate to the
instruction count).

Interpretation: the win is the removed per-level module deep-copy -- ~5.9K
instructions per recursion level for the tiny sieve module (8.5M / pi(12000)=1438
levels). It SCALES with module size: a real app module (hundreds of functions,
large instruction vector, populated resolution indexes) would pay a far larger
per-level clone, so sieve is the FLOOR of the benefit, not the ceiling. The rows
that never re-enter `call_function` -- fib/mutual (recursion mode reconstructs
the interp stack, no `call_function`), callext (ext leaf deopts via the
reinterpret path, returns `NotCompiled`, not the clone else-arm) -- are neutral,
as expected. (An early single-shot callext -1.32% was measurement noise; the
interleaved min shows -0.01%.)

## Native-stack bytes per level + cap adjudication

Measured at `dispatch_loop` (one hit per BEAM level, present in both builds), $sp
delta across consecutive deep hits, sieve N=12000:

| build    | bytes/level |
| -------- | ----------: |
| baseline |        5808 |
| after    |        5840 |

The clone did NOT contribute to the PERSISTENT per-level frame, and removing it
did not shrink it (it grew ~32 bytes / +0.5%, from the by-value `Arc` param +
`dispatch_module` seed). Reason: `Arc::new(module.clone())` builds its
`DreamModule` temporary in `Dispatcher::new`'s frame, and
`Dispatcher::new(...).run()` pops `Dispatcher::new` BEFORE `.run()` descends into
the nested recursion -- so the clone is a TRANSIENT frame on the actively-
descending innermost level (what lane R's gdb caught as "frame #1"), not a
per-level tax on stack depth.

Consequence: `DREAM_JIT_NATIVE_RECURSION_CAP` stays 512. The ~3 MiB envelope is
unchanged (512 x 5840 = 2.99 MiB, was 512 x 5808 = 2.98 MiB), still safe on the
smallest 8 MiB stack. No proportional raise is justified -- the brief's "if your
fix shrinks the frame, raise the cap" precondition does not hold. The native
bounce is fully intact: with `DREAM_JIT_STACK_RED_ZONE=0` sieve N=16000 still
overflows the main thread (the fix is behaviour-preserving; it did not flatten
the recursion -- that is #22's codegen work).

## Module-lifetime contract: statement + proof

Contract before: the `call_function` re-run owned a PRIVATE deep-clone of the
module, independent of the module-table Arc, living exactly as long as the
transient fresh `ProcessImpl` (pid `0.0.0`, never in the process table),
released at `call_function_inner` return.

Contract after: the fresh process SHARES the caller's Arc via
`dispatch_module = Some(Arc::clone(caller_arc))`. This is strictly a subset of an
existing pin -- the re-run is synchronous and nested within the caller's
`execute_jit`, during which the caller already holds the module alive as its
running `cur_module`. So sharing pins the module for NO LONGER than it is pinned
today, and (an Arc bump can only extend life, never shorten it, and cannot
outlive the caller's own pin) cannot free it under a dispatcher frame either. The
fresh process runs non-preemptibly to completion, `Dispatcher::new` takes the
Arc into `cur_module`, and both drop at return -- refcount balanced, no leak.

Proof (green): `purge_live_frame_oracle` (check_process_code detects a live
old-frame holder; soft_purge refuses while one exists; purge kills the holder and
DROPS the old generation), `dream_code_reload_diff`,
`dream_code_delete_reload_diff`, `dream_code_purge_after_delete_diff` -- all
match OTP.

## Gates (all green)

- `just gate` (fmt-check + clippy -D warnings + check-layers + fixture provenance
  + trace oracle).
- `dreamvm-jit-cranelift` `--features unsafe-jit`: 155 pass (equivalence,
  reduction_accounting, recursion_fairness, recursion_live, compile_and_run).
- `dreamvm-interp` `--features unsafe-jit`: 607 pass (the differential oracles).
- code reload / delete-reload / purge-after-delete diffs: 3 pass.
- `purge_live_frame_oracle`: 3 pass.
- release `sieve_stack_overflow` (`-p dreamvm --release --features unsafe-jit`):
  pass; guard-off failing arm still overflows (bounce intact).
- `cargo test --workspace --no-run` + `-p dreamvm -p dreamvm-cli --features
  unsafe-jit --no-run`: clean.

## Not done / leads (report-only, breakthrough watch)

- FLATTENING the bounce is #22's job. This lane only made the per-level re-run
  cheaper; the native-run-then-deopt-then-full-reinterpret shape (each level runs
  the compiled body, deopts at the first `Call`, and re-runs the WHOLE function
  interpreted) is untouched and is where the real sieve cliff lives.
- Same-class per-level setup cost still on the bounce: `call_function` builds a
  FRESH `ProcessImpl` per level (x-reg bank, mailbox, heap arena init). For sieve
  that is a similar magnitude to the clone we removed (a few thousand
  instructions/level) and is NOT addressed here -- a candidate for a pooled /
  reused single-call process on the deopt re-run path. This is the un-decomposed
  tail of the "~40us call_function process-setup floor" note.
- The clone win scales with module size; the committed rows all use tiny
  fixtures, so 0.17% is the floor. A large-module deep-recursion differential
  (or an alloc-count assertion on the re-run) would quantify the ceiling; not
  built here.
