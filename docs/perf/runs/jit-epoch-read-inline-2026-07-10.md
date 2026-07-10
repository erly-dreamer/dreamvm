# JIT epoch read: shim call -> inline atomic_load, 2026-07-10

Wave-2 lane J. Attacks the LEAD of `export-call-cache-2026-07-10.md`: on the
JIT-compiled cross-module `CallExt` row (`jit_callext_a:run/2`), reading the
global code-load epoch cost ~15% of cycles -- `shim_code_load_epoch` (8.4%) +
`dreamvm_interp::code_load_epoch` (6.7%), two non-inlinable frames per loop
iteration, second only to the 46% JIT body (`jit_run_2_1`). Both frames just
read one global `AtomicU64`.

## Hypothesis

Each native cross-module `CallExt` bakes the callee's Cranelift `FuncId` into
the caller's machine code. To honour OTP hot-swap (the next fully-qualified
call must run reloaded code), the compiler emits, at each `CallExt` site, a
read of the global `code_load_epoch` and a compare to the compile-time
snapshot `epoch0`; on a mismatch it deopts to the interpreter, which
re-resolves through the live `module_table`. The read went through
`shim_code_load_epoch` (a C-ABI shim callable from JIT code) which called
`dreamvm_interp::code_load_epoch()` (Acquire load of the static). That is a
call/ret to the shim, argument staging (frame/ctx/3 zeros), a second call/ret
to the pub fn, and the load -- for a value that is one 8-byte global.

The shim existed to give a genuine Rust Acquire load opaque to Cranelift (so it
could not be reordered across the guard). Cranelift's own `atomic_load` gives
the same guarantee inline.

## Change

Emit the epoch read as an INLINE Cranelift `atomic_load` in
`emit_ext_epoch_guard`. The epoch static's address is a process-lifetime
constant, exposed by a new `dreamvm_interp::code_load_epoch_addr() -> usize`
and baked as an `iconst` immediate; the guard does
`atomic_load.i64` + `icmp ne epoch0` + `brif deopt` -- one load replaces the
call/ret/call/ret round trip.

`shim_code_load_epoch` had exactly one caller and is now dead: removed from the
`unsafe-jit` impl, the safe-stub, both feature re-export blocks, the symbol
registration, the `declare_shim`, and the `ShimIds` field. `emit_ext_epoch_guard`
loses its `jit_module`/`shim_ids`/`frame_ptr`/`ctx_ptr`/`zero` params (and the
`too_many_arguments` allow) -- it now takes `(builder, epoch0, deopt_block)`.

### Correctness -- the reload observation boundary

Two axes, both preserved:

- **Memory order.** `atomic_load` is documented SeqCst, strictly stronger than
  the Acquire `code_load_epoch` used, and it "creates happens-before edges that
  order normal loads and stores" (opcode contract), so Cranelift will not
  reorder the guard across it. Observing the reload's Release
  `bump_code_load_epoch` here still implies the newly-installed `module_table`
  code is visible -- the exact Acquire/Release pairing the opaque shim call gave.
  `MemFlagsData::trusted()` is `aligned + notrap`, NOT `readonly`, so the load is
  never CSE'd / hoisted across iterations (the epoch is genuinely mutable shared
  state).

- **Observation boundary.** The load is emitted PER `CallExt` SITE and reads the
  LIVE global each time the guard runs -- identical to the per-site shim call. A
  concurrent mid-region reload is observed at the next external-call boundary
  (OTP late-binding). This is the decisive reason to prefer the inline-load shape
  (a) over a hoist-to-region-entry batch (b): batching a long-running region
  (e.g. a 5M-iteration callext loop) to a single entry snapshot would let a
  concurrent reload go unobserved for the rest of the region -- a real divergence
  from OTP, where each `call_ext` independently re-reads the export table. Shape
  (a) removes both call frames while keeping exact per-call observation, so (b)'s
  additional saving (one predictable `icmp`/`brif` per call) is not worth the
  semantic regression.

Test proof: `tests/callext_epoch_guard.rs` bumps the global epoch *between* two
`execute_jit` calls without clearing the cache (the concurrent-reload window
`sync_epoch` cannot cover) and asserts the per-`CallExt`-site guard deopts
(`NotCompiled`) on the second run, never the stale native entry. Both cases
(`callext_epoch_guard_deopts_on_code_load`,
`mixed_local_and_cross_module_head_native_lowers_and_deopts_on_reload`) pass
unchanged -- the inline load reads the bumped value exactly as the shim did.

## Method

- Binaries: `dreamvm.before` (baseline `4697e3e1`) vs `dreamvm.after` (this
  change), both release, `unsafe-jit` default-on (ADR 0024), same slot target.
- `perf stat -e instructions:u,cycles:u`, interleaved before/after, min of 8.
  The difference boot-cancels: boot is byte-identical across the two builds, so
  `before_min - after_min` is the pure loop delta (boot contributes 0 to the
  subtraction). Boot measured separately (`run/2 0 0`, min of 6) to express the
  win as a fraction of the loop.
- Gauges: `callext` (`jit_callext_a:run/2 5000000 0`, the target row);
  `callext_bif` (`callext_bif_loop:run/2`, static-BifTable append path -- must not
  move); `fib` (`fib:fib/1 35`) and `mutual` (`rec_mutual:mf/1 32`) recursion
  controls (they also compile with epoch-guard-free bodies -- confirm no
  regression).

## Results

Whole-process (boot-inclusive), min of 8 interleaved:

| row         | ins before | ins after | d ins    | cyc before | cyc after | d cyc     |
| ----------- | ---------: | --------: | -------: | ---------: | --------: | --------: |
| callext     |  806.04 M  | 750.93 M  | -6.84%   |  195.47 M  | 160.17 M  | -18.06%   |
| callext_bif |  596.66 M  | 596.71 M  | +0.01%   |  128.76 M  | 129.65 M  | +0.70%    |
| fib         | 1408.16 M  | 1408.17 M | -0.00%   |  348.72 M  | 348.68 M  | -0.01%    |
| mutual      |  423.04 M  | 422.97 M  | +0.02%   |  116.24 M  | 115.70 M  | -0.46%    |

callext boot-subtracted (boot min: 90.12 M ins / 41.63 M cyc):

| loop-only   | before    | after     | delta                 |
| ----------- | --------: | --------: | --------------------- |
| instructions| 715.92 M  | 660.81 M  | -55.11 M (-7.7%)      |
| cycles      | 153.84 M  | 118.54 M  | -35.29 M (-22.9%)     |

Per iteration (5e6): saved ~11 instructions, ~7.1 cycles. The cycle win (22.9%
of the loop) exceeds the instruction win (7.7%) because the eliminated frames
are two call/ret round trips -- cycle-heavy (return-stack / pipeline) relative to
their instruction count. Controls are flat within run-to-run noise: `callext_bif`
uses the static-BifTable append path (no epoch-guarded native call), and `fib` /
`mutual` are recursion with no cross-module `CallExt` -- confirming the recursion
regions the guard-free path shares carry no regression.

AFTER profile (`perf record -e cycles:u`, `run/2 20000000`): **`shim_code_load_epoch`
is gone from the top set entirely** (was 8.4%). `dreamvm_interp::code_load_epoch`
is now a residual 0.34% (was 6.7%) -- its remaining callers are the non-JIT
reload machinery (`resolve_export_call_cached`, `JitCache::sync_epoch`), not the
JIT hot path. `jit_run_2_1` rises to 66.1% (was 46%): the inline load is absorbed
into it and the total cycle count dropped, so it dominates a larger share.

## Verdict

KEEP. The named ~15% epoch-read cost on the callext row collapses to one inline
load: -18.1% cycles whole-process, -22.9% cycles boot-subtracted, with zero
regression on the controls. The reload observation boundary is byte-identical
(per-site, live read, SeqCst >= Acquire), pinned by the unchanged
`callext_epoch_guard` + `jit_callext_reload` + `jit_reload_invalidation` +
`export_call_cache_reload` + `purge_live_frame_oracle` + `cfg_reload` +
`dream_code_reload_diff` suites. The implementation is also simpler: one dead
shim removed from both feature configs.

## Tests

- `dreamvm-jit-cranelift --features unsafe-jit`: full run green, incl.
  `callext_epoch_guard` (2), `equivalence` (interp-vs-JIT byte-match),
  `reduction_accounting`, `trap_bif_deopt`, `recursion_*`.
- Reload / purge oracles green: `dreamvm-ir` `export_call_cache_reload`;
  `dreamvm` `--features unsafe-jit` `jit_callext_reload` + `jit_reload_invalidation`
  (real `.beam`, OTP 29.0.1); `dreamvm-sched` `purge_live_frame_oracle` +
  `cfg_reload`; `dreamvm-cli` `dream_code_reload_diff`.
- Both feature configs build (`unsafe-jit` on and off).

## Leads observed (reported, not chased)

- **Region re-entry is the next callext cost after the JIT body.** With the
  epoch shim gone, the top non-`jit_run_2_1` rows on the callext profile are the
  per-yield region re-entry path:
  `run_one_with_same_process_continuation` (9.0%) + `try_call` (2.4%) +
  `run_slot` (2.6%) + `execute_jit` (1.4%) + `try_jit_local_leaf` (1.2%)
  ~= 16.6%. The callext loop yields on its reduction budget and re-enters the
  JIT through the full hook/dispatch path each time; that entry/exit boundary,
  not any per-iteration shim, is the next lever. Different class from the epoch
  shim (scheduler re-entry, R2a/R6 territory), so noted, not touched.
- No other epoch-class non-inlinable shim remains in the callext hot path: the
  callee arithmetic does not surface a `shim_bif2` row in the top set (raw-fixnum
  lowered), and the native callee call is a direct Cranelift `call` to a baked
  `FuncId`, not a shim.
