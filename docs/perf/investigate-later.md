# Investigate deeper later -- unmeasured structural wins

A queue of performance levers surfaced by the 2026-06-30 data-model
investigations (term/heap/GC, process/mailbox/scheduler, interp/IR/BIF/ETS).
**These are structural suspicion, not benchmarked** -- the 2026-06-30
application-latency run measured a process/dispatch-bound Phoenix path and did not
isolate any of these. The discipline before committing to any of them: build the
bench that stresses the workload it claims to help, A/B on a quiet host. Most of
these need a bench the Phoenix run did NOT exercise (binary decode, record/map
allocation, ETS keyed-select).

Promote a candidate to `experiments/<lever>.md` + a `perf/<lever>` branch when we
decide to scope it. Nothing here is off the table, including the large arcs.

## Fresh leads from the 2026-07-10 macro profiles (see runs/macro-profiles-2026-07-10.md)

- **Tabled-immediate true/false in `shim_store_bool`.** The 2026-07-09
  UAF fix atomic-boxes the cached bool terms (correct); the CHEAPER
  shape is the canonical tabled atoms as immediates (zero refcounting
  on every JIT boolean-guard store). Blocked on giving the shim's
  static init a path to atom-table identity ('true'/'false' are
  pre-seeded); the regression test
  `store_bool_caches_thread_shareable_terms` would flip to asserting
  immediate-or-atomic. Small, measured lane.
- **`ForceCloseResourceDropHook::on_term_dropped` per-drop cost**: 2.6%
  of sieve, a pure-list workload that owns zero resources. Why is a
  resource hook consulted per term drop? Candidate: gate per-process
  (has-resources flag) or per-type before the virtual call.
- **Loader/disassembly cold cost**: erly disasm + ir lower are ~7% of a
  37ms sieve run (boot share) and a standing tax on compile-shaped
  workloads that load modules continuously. Ties into the existing
  cold-start experiment arc.
- (The headline macro leads -- the export-call-cache arc_swap load cost
  and the seam program -- are queued in `docs/process/backlog.md`, not
  here.)

## v0.7 perf campaign status (2026-07-07)

The campaign has landed a sequence of crate-scoped perf levers on main, each
fresh-eyes-reviewed where non-trivial and A/B-verified (comparative,
load-controlled: the host carries unavoidable background load, so the A/B is
current-vs-baseline back-to-back, not absolute-quiet). The JIT recursion arc
CONVERGED this campaign: every unbounded JIT shape (self-tail, mutual,
cross-module CallExt, tail cycles) has a yield-safe native lowering, plus the
Tier-2 cross-op unboxed lattice.

Landed levers (detail in each bullet's LANDED note below or the experiment doc):
- **W1**: ETS `read_concurrency` (hash backend, 16-shard, ~1.9x at 32 readers);
  Process cold-state rare-state hoist (1688 -> 1240 B); `lists` member/keyfind/
  keysearch/keymember/keytake borrow-streamed (keyfind hit_front -98.5%); JIT
  CallExt coverage.
- **W2**: JIT tail-call cycles native (the `tailchain` 50.99 -> 26.80 lever);
  SpawnDefaults lock-free (ArcSwap, ~40% per-`get` cut); ProcessBifCtx wakeup-
  Vec reuse (pingpong mallocs 17 -> 15 / round-trip).
- **W3**: JIT Tier-2 cross-op unboxed lattice (lattice-active loop ~17x JIT-vs-
  interp); live-pid set sharded (N=8 contains 146 -> 22 ns); ETS `ordered_set`
  `read_concurrency` (ShardedBTree, keyed 1.34x); `maps` keys/values/to_list/
  map_next borrow + inline tuple2/tuple3 (-1003 mallocs/to_list at n=1000).
- **W4**: JIT Tier-2 overflow FIX (a fresh-eyes review caught a silent i64 Add/
  Sub wrap + inert-lattice-tests; fixed + real lattice-active coverage; SOUND on
  re-review); `call_ext` MFA intern (ExtFunc::bif_ref cache + SmallVec args,
  -3 mallocs/call); Process monitor/link cluster hoist (1240 -> 880 B,
  cumulative -48%); `lists` keydelete/keyreplace/keystore borrow-streamed.
- **W5**: JIT path-sensitive lattice admission for exit-only accumulator writes
  plus the call-clobber soundness fix; `lists:delete/2` borrowed scan and
  suffix reuse plus empty/singleton `lists:subtract/2` fast paths;
  `ProcessHeap` young+old region co-location for the `unsafe-arena` spawn path.
  The call_ext borrowed-key / cached-miss fastpath was tried and reverted after
  a static-BIF `callext_bif` release-binary regression.
- **W6**: JIT Tier-2 boolean-returning `Bif2` comparisons (`X = A < B`) now
  lower to guarded native `icmp` plus a boolean store shim; `bif_cmp_chain` n64
  JIT median 6.02us -> 4.16us (29% faster), with float operands deopting to
  the interpreter.
- **W7**: JIT Tier-2 straight-line leaf lattice now keeps raw fixnum values
  across arithmetic BIF chains and flushes once at `Return`; `chain_add` n64
  JIT median 3.25us -> 3.07us (10% faster), with a bignum-range flush test.
- **W8**: `dreamvm-process` now materialises each `InboxProducer` lazily.
  Fresh `+S1` inboxes and standalone `Process::new` no longer allocate or drop
  an `Arc<InboxProducer>` unless the cross-scheduler inbox directory asks for a
  stable handle. The tight `spawn_new_loop` binary A/B measured 718 ms -> 578 ms
  (after 1.24x faster), and the profile moved `drop_in_place<Inbox>` from 18.6%
  to 0.4%.
- **W9**: Large dense-small-integer `select_val` tables now use an IR-side
  dense index while small and sparse tables keep the linear scan; the 64-case
  dispatch bench moved hit-last x1000 478.99us -> 299.76us and miss x1000
  508.54us -> 338.63us. `ProcessBifCtx` now also reuses the cold code-change
  output Vecs (`loaded_modules` / `deleted_modules`) from scheduler scratch.
- **W10**: Binary match fast paths reuse u64 readers for small equality and byte
  chunks; `dreamvm-bif-erlang` atom-name helpers compare canonical atom names
  without a BIF-local cache lock; ETS tables maintain atomic object counts so
  `info(size)` no longer walks materialized storage.
- **W11**: JIT Tier-2 recursion-mode segment lattice now carries raw fixnum
  results across straight-line segments inside recursion bodies, with coherent
  slab flushes at native calls, recursion tail calls, allocate-deopt edges, and
  slab-observing shims. Focused `jit_recursion` local Criterion moved
  `fib_n30` JIT about 72.75ms -> 65.66ms and `fib_n32` about 189.78ms ->
  176.48ms; mutual recursion stayed neutral.
- **W12**: JIT Tier-2 exact small-integer branch and select lowering now keeps
  the unboxed lattice live across `is_eq_exact` and small integer `select_val`
  loop headers. Focused local Criterion moved `count_loop` JIT about 2.06ms ->
  0.82ms, `fib_n30` JIT about 65.66ms -> 41.45ms, `fib_n32` about 176.48ms ->
  109.10ms, and mutual recursion about 116.16us -> 103.90us (`n1000`) /
  294.36us -> 247.83us (`n4000`). A release-binary parent/current A/B also
  confirmed the win at CLI scope: `fib(35)` median 925ms -> 580ms,
  `rec_mutual:mf(32)` 238ms -> 154ms, and an amplified `gc_stress:run/2`
  count loop 46ms -> 32ms.
- **W13**: Default logging now caps `cranelift_jit::backend` at `warn` unless
  the operator explicitly sets `DREAM_LOG` / `RUST_LOG`. The release binary no
  longer emits full CLIF at INFO for each JIT compile, keeping `dreamvm run`
  stderr quiet and removing that cold-run measurement noise.
- **W14**: Static `erlang:++/2` `call_ext` sites now take an early
  static-BIF path before the generic intercept chain when no debugger or
  interpreted-module breakpoint is active; `maybe_increment_call_count` also
  uses the borrowed VM-registry fast-zero gate. Focused release A/B moved
  `callext_bif_loop:run/2` median 1335ms -> 913ms while the adjacent
  user-module `callext` row stayed neutral at 222ms median. The full throughput
  oracle moved `callext_bif` ratio 40.29 -> 27.16. Details:
  `docs/perf/runs/callext-bif-fastpath-2026-07-07.md`.
- **W15**: The `ring` profile found two per-slot scheduler drains cloning every
  live pid and re-looking each one up to find rare parked work:
  `serve_parked_check_process_code_requests` and `resume_completed_traps`.
  `ProcessTable` now scans process values directly and clones only pids with
  pending introspection or pending trap futures. Focused release A/B on
  `ring:run/2 1000 50000` moved 1.562s -> 259.5ms, a 6.02x speedup. The next
  full throughput oracle moved `ring` out of the top slot at 7.38x; the current
  highest row is `callext_bif` at 27.46x. Details:
  `docs/perf/runs/ring-pending-scan-2026-07-07.md`.
- **W16**: The post-fastpath `callext_bif` profile showed the intercept chain
  gone and the cost moved to static BIF dispatch itself. The statically-safe
  `erlang:++/2` call_ext path now calls a narrow direct append helper after
  preserving trace and reduction semantics, bypassing `BifTable::dispatch` for
  that one static BIF. `erlang:++/2` also keeps short copied-left prefixes in a
  local buffer and spills to `Vec` only for longer left operands. Focused
  release A/B moved `callext_bif_loop:run/2` 965.3ms -> 913.8ms, a 1.06x
  speedup; the next full throughput oracle moved `callext_bif` 27.46x ->
  24.67x. Details:
  `docs/perf/runs/callext-bif-direct-append-2026-07-07.md`.
- **W17**: The residual `callext_bif` profile still showed default-off
  call-profile gates on the hot path. The trace helper now reads call-count,
  call-time, and call-memory activity through one slot-scoped registry borrow
  and then delegates to the existing detailed helpers only for active classes.
  Focused release A/B moved `callext_bif_loop:run/2` 941.7ms -> 820.8ms; the
  branch full throughput oracle matched OTP and moved `callext_bif` to 23.37x.
  Details: `docs/perf/runs/callext-profile-gates-2026-07-07.md`.
- **W18**: The JIT integer store shim now skips the generic `Term` drop path
  when both the previous slot and the new result are fixnum immediates. Heap
  slots and bignum promotions still use the existing assignment path. Focused
  release A/B moved amplified `tailchain` 1539ms -> 1210ms median, `fib(35)`
  583ms -> 526ms median, and `rec_mutual:mf(32)` 149ms -> 144ms median. The
  integrated full throughput oracle matched OTP and reported `tailchain`
  12.29x, `fib` 9.97x, `mutual` 11.16x, and `callext_bif` 23.61x. Details:
  `docs/perf/runs/jit-store-int-fastpath-2026-07-07.md` and
  `docs/perf/runs/perf-batch-callext-jit-2026-07-07.md`.
- **W19**: Direct static `erlang:++/2` dispatch now gets the raw
  `len(arg1) / 32` cost from the append walk itself and borrows the X-register
  operands until trace or error handling needs an argument array. That removes
  the generated cost-function walk and the unconditional two-term arg array
  from the no-trace success path. Focused release A/B moved
  `callext_bif_loop:run/2` 785.2ms -> 744.0ms. The integrated full throughput
  oracle matched OTP and reported `callext_bif` 22.23x. Details:
  `docs/perf/runs/callext-bif-single-walk-2026-07-07.md`.
- **W20**: The non-tail `CallExt` opcode now recognizes the static
  `erlang:++/2` BIF immediately after `save_calls` and before entering the
  shared MFA-resolution funnel when no debugger or interpreted-module
  breakpoint reroute is active. The path preserves the `CaughtDispatch` guard
  and reuses the existing direct append trace, profile, reduction, and
  exception handling. Focused release A/B moved `callext_bif_loop:run/2`
  761.7ms -> 717.7ms. The integrated full throughput oracle matched OTP and
  reported `callext_bif` 21.52x. Details:
  `docs/perf/runs/callext-bif-op-fastpath-2026-07-07.md`.
- **W21**: `erlang:++/2` now follows OTP's nil-RHS append fast lane. When RHS
  is nil, the append body validates the LHS, charges the walked-list cost, and
  returns the original LHS instead of rebuilding the left spine. The borrowed
  direct helper reports `KeepLeft`, so the direct `CallExt` append path can
  charge reductions and advance without assigning `X[0]`. Focused release A/B
  moved `callext_bif_loop:run/2` 714.5ms -> 618.4ms. The integrated full
  throughput oracle matched OTP and reported `callext_bif` 17.91x. Details:
  `docs/perf/runs/callext-bif-nil-rhs-append-2026-07-07.md`.
- **W22**: Hot type-test and comparison guard opcodes now branch through the
  dispatcher's loop-local `ip` instead of flushing through
  `with_canonical_state` on every guard. Small-int exact/comparison guards
  compare raw `i64` values first, then fall back to the existing `Term` APIs for
  mixed numeric, boxed, and structural cases. Focused release A/B moved
  `callext_bif_loop:run/2` 608.5ms -> 559.0ms; adjacent `fib`, `sieve`, and
  `jit_callext` smokes were neutral or positive. The integrated full
  throughput oracle matched OTP and reported `callext_bif` 16.81x. Details:
  `docs/perf/runs/callext-bif-guard-local-2026-07-07.md`.
- **W23**: The hot successful interpreter-dispatch path now returns `Ok(())`
  instead of materialising and dropping `DispatchStep::Continue` for every local
  opcode. Terminal steps and interpreter errors leave through a private stop
  enum, preserving the existing boundary flushing and finalize behavior.
  Focused release A/B moved `callext_bif_loop:run/2` 546.4ms -> 531.9ms at 5M
  iterations and 1.104s -> 1.054s at 10M iterations. Same-run profiles moved
  `drop_in_place<DispatchStep>` from 10.16% self time to 1.05%. The integrated
  throughput oracle matched OTP and reported `callext_bif` 16.17x. Details:
  `docs/perf/runs/callext-bif-dispatch-continue-2026-07-07.md`.
- **W24**: The untraced, no-`save_calls` static `erlang:++/2` `CallExt` path
  now stays on the dispatcher's loop-local `ip` and `fcalls` state instead of
  flushing through `with_canonical_dispatch` for every append call. Debugger,
  breakpoint, tracing, `save_calls`, dynamic BIF, process-BIF, user-module, and
  autoload cases still route through the canonical handler. Focused release A/B
  moved `callext_bif_loop:run/2` 516.6ms -> 474.0ms at 5M iterations and 1.016s
  -> 949.7ms at 10M iterations; adjacent `fib`, `jit_callext`, and `sieve`
  smokes were neutral. The branch throughput oracle matched OTP and reported
  `callext_bif` 14.24x. Details:
  `docs/perf/runs/callext-bif-append-local-2026-07-07.md`.
- **W25**: The JIT now admits the cached static `erlang:++/2` `CallExt` shape
  as a local BIF operation inside self-tail loops and lowers it through a narrow
  append shim over X0/X1. Success stays native, preserves nil-RHS `KeepLeft`,
  and charges the append body's raw reduction cost; failure deopts so the
  interpreter raises through the canonical `CallExt` exception path. Self-tail
  loops are excluded from `ext_callable` because they can yield, and the live
  leaf-JIT gateways now step aside for tracing, `save_calls`, global call
  profiles, and breakpoints. Focused release A/B moved `callext_bif_loop:run/2`
  489.2ms -> 181.0ms at 5M iterations and 940.7ms -> 349.8ms at 10M
  iterations; adjacent `fib`, `jit_callext`, and `sieve` smokes were neutral.
  The branch throughput oracle matched OTP and reported `callext_bif` 4.91x.
  Details: `docs/perf/runs/jit-static-append-callext-2026-07-07.md`.
- **W26**: Tier-2 raw integer stores now inline the hot fixnum-over-fixnum case
  instead of always calling `shim_store_int`. Codegen range-checks the raw result
  and checks the old X slot's tag; if both are fixnums it writes the tagged word
  directly, otherwise it falls back to `shim_store_int` for bignum promotion or
  heap-slot replacement. Focused frame-pointer release A/B moved
  `jit_tailchain:run/1 100000000` 1.215s -> 982.6ms, a 1.24x speedup; `fib` and
  `rec_mutual` smokes were positive and `ring` was neutral. The normal release
  throughput oracle matched OTP on every covered workload. Details:
  `docs/perf/runs/jit-inline-fixnum-store-2026-07-07.md`.

Headline A/B (W1+W2, runs/wave12-ab-2026-07-06.md): tailchain 50.99 -> 26.80,
gen_server 8.65 -> 5.44, ring 34.27 -> 30.87, every row a win or neutral. The
absolute ratios are still far from the 1.5x bar on compute-heavy rows (the
structural JIT-shim-per-op + dispatch-cliff remain); a truly-quiet (load < 1)
re-measure for the `status.md` compute-microbench table is owed.

Open next-wave candidates (the found-but-not-fixed, routed here):
- **JIT**: the direct compute-cliff header work now covers `is_lt` / `is_ge`,
  `is_eq_exact`, small integer `select_val`, and the static append `CallExt`
  shape inside self-tail loops; raw integer stores now inline the
  fixnum-over-fixnum case and keep `shim_store_int` only as the slow path. After
  W26 the highest integrated residuals remain compute-heavy native rows
  (`tailchain`, `mutual`, `fib`) rather than the static-BIF append row, but the
  old store shim is no longer the top tailchain symbol. Next JIT work should
  come from fresh release-binary profile evidence. Plausible follow-ons are
  native tail-cycle accumulator propagation across SCC members, a native large
  dense `select_val` path if a JIT workload shows that shim hot, or additional
  Tier-2 opcodes if a profile shows slab-observing shims dominating a hot
  compiled region.
- **call_ext**: the worst static-BIF case (`erlang:++/2`, the
  `callext_bif` row) is now routed around the generic intercept chain and, for
  that one static BIF, around `BifTable::dispatch`; its default-off call-profile
  gate now uses one registry borrow; the direct append path also avoids the
  generated cost-function walk and no-trace argument array; the non-tail
  `CallExt` opcode also bypasses the shared MFA-resolution funnel for this
  exact static BIF when debugger and breakpoint reroutes are inactive; and the
  nil-RHS append case validates and returns the original LHS instead of
  copying it. The hot type-test and comparison guards for this row now branch
  through the loop-local `ip`, removing the old guard-helper/canonical-state
  flush from the top profile. The hot successful dispatch path also avoids
  materialising `DispatchStep::Continue`, moving the measured `DispatchStep`
  drop glue out of the top profile. The untraced static append opcode path now
  also charges and advances through loop-local state. The JIT now lowers this
  same static append `CallExt` inside the self-tail loop, moving `callext_bif`
  to 4.91x on the branch oracle. Further `callext_bif` work should start from a
  fresh post-JIT profile rather than older append allocation, guard-helper,
  dispatch-return, or canonical-state evidence. The broader
  `try_intercept_*` string-compare chain still runs for external calls other
  than this static BIF and should only be widened from fresh profile evidence.
  `ProcessBifTable::lookup` and apply/dynamic lookup still allocate owned MFA
  strings. A borrowed-key / cached-miss skip attempt looked good in lookup
  microbenches but regressed the release `callext_bif` static-BIF row, so it
  stays parked unless the codegen or layout cause is understood. Review of the
  call-profile gate also found that direct process-BIF dispatch and bytecode
  `Apply` / `ApplyLast` user-module fallbacks do not route through the
  call-profile entry hook; that is a separate trace-coverage follow-up and needs
  an oracle before any perf reshaping.
- **lists**: full multi-removal `lists:subtract/2` still uses the materialized
  fallback. The retained fast paths cover empty RHS and singleton RHS; a broader
  borrowed drop-plan prototype regressed sparse multi-removal.
- **process**: `ProcessHeap::with_capacity` was already live and
  `Process::new` already resolved `SpawnOpts::min_heap_size` before heap
  construction, so the eager-heap-capacity hypothesis was false as a fresh
  lever. The measured follow-ons landed: `ProcessHeap` boxes young+old
  `Region`s together under `unsafe-arena`, and `Inbox` now allocates its
  `Arc<InboxProducer>` lazily. Local `spawn_new_loop` binary A/B for the inbox
  producer lever measured `before` 718 ms, `after` 578 ms, after 1.24x faster.
  The `+S1`/standalone `Process::new` producer allocation is closed; at N>1 the
  directory still must publish a stable producer handle for every live process,
  so any remaining producer work needs a multi-scheduler spawn profile rather
  than the sans-io `Process::new` loop.
- **sched**: the deeper ProcessBifCtx legs remain: cached handles,
  generation-stamped snapshots, and the armed ArcSwap trigger. The old
  `spawn_requests` Vec was dead context plumbing and was deleted after a
  live-reference audit; the `loaded_modules` / `deleted_modules` cold Vecs now
  reuse scheduler scratch like `wakeups` / `signal_wakeups`. The pending-work
  index shipped on 2026-07-08 and removed the remaining `ring` value scans for
  spawn intents, introspection, and traps. Follow-up scheduler work should use
  the new post-index profile, where slot machinery, clock reads, queue work,
  and same-pid context reuse are the visible candidates.
- **ETS**: the ShardedBTree range-query regression (0.84x -- a k-way merge heap
  or per-shard lock-release could narrow it); `write_concurrency` / CATree.
- **live-pid**: epoch-based reclamation or a dense generation-indexed table
  (follow-on to the 16-shard set).
- **maps**: HAMT `keys`/`values` pay `as_map` collect+sort for order-stability
  (OTP allows "any order"; a behavior question, not pure perf).
- **monlink**: a workspace `.map_or(..)` -> `.is_none_or(..)` clippy sweep
  (cosmetic; the hoist introduced ~30 new sites).

Other findings (low severity, not yet addressed):
- Two `.beam` fixtures (`nested_receive_saveptr`, `ref_reply_match`) show non-
  deterministic `gen-fixtures` churn despite `+deterministic` (likely an erlc
  line/debug-info corner; provenance tracks source hashes so it is noise, not
  correctness). Worth a dedicated investigation pass.

## Scheduler: compute-parallel scaling regressed past +S4 -- RESOLVED 2026-07-02 (#31)

**Root cause (profiled, not guessed): a shared-`Arc` refcount RMW on the
per-local-call trace gate.** `perf record` of the regressing +S8 point (now that
`perf` is available -- user-space `task-clock:u` sampling under seccomp:unconfined +
`CAP_PERFMON`) showed **85% of CPU in
`dreamvm_bif_erlang::vm_registries::current_or_fallback`**. The per-local-call
trace gate (`any_call_count_active` / `any_call_time_active` /
`any_call_memory_active`, hit three times per call by `local_call_trace`) went
through `trace_vm()` -> `current_or_fallback()`, which CLONES the slot-scoped
`Arc<VmRegistries>` just to read one `AtomicU64` counter. Every scheduler thread
shares the daemon's single `Arc`, so that refcount cache line ping-ponged across
all cores (an atomic RMW needs exclusive ownership) -- the classic "shared atomic
on the hot path," and it got monotonically worse with core count.

**Fix (`vm_registries::with_current_or_fallback`):** read the counter through a
BORROW (`CURRENT_VM.with(|c| f(c.borrow()...))`) instead of cloning the `Arc`. A
shared read keeps the line in Shared state (no invalidation traffic), so the gate
scales flat. The three `any_*_active` gate functions now use it; the write paths
(only reached when tracing is actually on) keep the `Arc` clone.

**Measured (2026-07-02, this 32-core box, `docs/perf/rigs/parscale.escript` N=16 D=3
W=400K):** +S1 9106 -> +S4 3982 (best) -> +S8 **5522 (regressed ~39%)** -> +S16 6259
BEFORE; +S1 7117 -> +S4 1389 -> +S8 **687** -> +S16 **478** AFTER. The regression is
gone and scaling is monotonic (+S8 is 8x faster; 14.9x at +S16 vs +S1). Re-profiled
+S8 confirms `current_or_fallback` is gone from the hot path (now `Dispatcher::run`
at 28% -- real compute). Regression rig committed as `dreamvm/examples/parscale.rs`
(in-process; a self-tail `CallOnly` worker so it is call-dense -- a bare-`Jump`
worker makes zero local calls and HID the bug).

**The doc's earlier code-read hypothesis was WRONG** (kept here as a lesson): it
blamed distribution quality / cache-cold landing and "ruled out" the trace gate by
never looking at it -- because the dev box had no `perf`. The `STEAL_MIN_VICTIM_LEN`
churn analysis and the spawn-placement / `REBALANCE_INTERVAL_SLOTS` / locality-steal
candidates were all red herrings. Lesson: a scaling regression is a profiling
question; a code-read guess with no profiler is worth less than nothing when it
"rules out" the actual cause. (`spawn_placement_enabled` for the compute path may
still help initial spread -- but it is a separate, smaller lever, not this bug.)

## Per-slot scheduler drains build a Vec every slot (frame-pointer attribution, 2026-07-02)

The pingpong `try_fold`/`from_iter` ~23% (mis-blamed on tuple copy above) is
actually the scheduler's **per-slot drains building `Vec`s even when there's
nothing to drain** -- the #31 class again, found by rebuilding with
`RUSTFLAGS=-Cforce-frame-pointers=yes` + `perf --call-graph fp` (release dwarf is
too shallow; do this FIRST next time).

- **`drain_spawn_intents` -- FIXED 2026-07-02 (~10% pingpong: 2065->1848ms).** Ran
  every slot and did `iter_pids().filter(|pid| get(pid).spawn_intent.is_some())
  .collect()` -- cloning EVERY pid (arc-C made `iter_pids` clone) + a `get()` per
  pid + a `collect`, all to find intents that are ~always zero in steady state.
  Now `ProcessTable::pids_with_spawn_intents` scans process VALUES directly (a
  bare `spawn_intent.is_some()` field read, no clone, no re-lookup) and clones
  only the (usually zero) intent-bearing pids. `drain_spawn_intents` 11% -> 1.3%.
- **`get_mut_with_pending_dist_roots` -- the ~4% cost is CLOSED via the leak fix
  (2026-07-02); a residual defer-to-GC restructure is now low priority.** Builds a
  `Vec<&mut Term>` chaining 9 `pending_dist_*` queues' `term_roots_mut` for the GC
  rootset every slot but only *needed* when GC runs (rare). An in-code counter had
  confirmed exactly 11 entries PERSISTED at +S1 (non-empty on 799995/800000 calls)
  -- **root-caused as a real LEAK and FIXED**: those were all in
  `pending_dist_link_exits` (outbound `EXIT_LINKED` signals), drained ONLY by the
  daemon serve loop, so the escript / `-eval` / `-run` / Gleam / mix paths (which
  drive via `boot_executor`, never draining the `pending_dist_*` queues) accumulated
  them forever. The fix (`fix/dist-link-exit-leak`, merged): don't queue a reverse
  DOP_EXIT on an UN-distributed node (`nonode@nohost` => no peer => no remote linker
  => sound to skip). So on the non-distributed path the queues are now EMPTY and the
  per-slot fold is cheap (nothing to fold) -- the ~4% is recovered AND the leak is
  closed. RESIDUAL (low priority): fix (1) **defer the dist-roots build to the GC
  branch** still matters for a HEAVILY-distributed node with genuinely-churning
  link-exits (the queues can transiently be non-empty there); delicate because the
  combined call co-fetches `proc` + the roots as disjoint `&mut` and the GC rootset
  is UAF-critical -- validate under both collector flips. Not worth it until a
  distributed workload shows the fold as hot.
- **`from_iter` on the pingpong path is now SPREAD THIN** after the drain + leak +
  tuple fixes -- the gen_server app profile (arc A above) shows it at ~3.6% with no
  single dominant caller (residual per-slot wakeup/signal/timer drains). Diminishing;
  attribute with frame pointers before chasing any single one.

## The biggest arcs (highest ceiling, multiple lanes converged)

> **STATUS 2026-07-02: arc A (refcount) and arc B (refc binaries) are BOTH SHIPPED.**
> The refcount atomic (arc A) is gone for process-local boxes (per-box bit-48 tag:
> `Rc` local, `Arc` shared) -- `experiments/arc-a-refcount.md`; binaries are `Arc<[u8]>`
> (arc B) -- `experiments/arc-b-refc-binaries.md`. Both ASan/differential-validated.
> The bullets below are the ORIGINAL analysis (kept as the trail); the residual within
> arc A is the flat-tuple double-alloc (partly addressed by inline SmallVec tuples) and
> the boxed-payload arena, and within arc B the offset-sharing sub-binary (B-2).

### A. Intra-process boxed-term cost -- atomic refcount [SHIPPED] + per-term malloc + double-alloc tuples

**GEN_SERVER APP-PATH PROFILE (2026-07-02, `docs/perf/rigs/gs_pingpong.escript` --
gen_server:call ping/pong, the real "pingpong" exit-criterion class, 13.8x off OTP
vs bare send/receive's ~10x): confirms arc-A refcount as the top structural lever.**
`perf` of 300K gen_server:calls (interpreter, unsafe-jit off = the safe path)
showed the cost SPREAD, no single dominant caller, dominated by: interpreter
dispatch (`Dispatcher::run` ~6%, JIT territory but the JIT is a default-off feature
gate so it does not help the safe-path measurement), **term clone/drop atomic
refcount (`Term::clone` ~2.9% + `Term::drop` ~3.5% + `Arc::drop_slow` -- the arc-A
refcount bullet below; the gen_server request/reply/{ref,reply} terms are boxed
pid/ref, so every copy is an atomic RMW),** the residual per-slot `from_iter`
drains (~7%, now spread thin after the 2026-07-02 scheduler fixes), pid-keyed
`get`/SipHash (~3.4%), and ~12% tokio-runtime idle overhead on the rt-workers
(NOT the receive-after timeout -- that uses the scheduler's own
`next_timer_deadline`, not a per-call tokio timer; the tokio % is parallel
idle-runtime work, not critical path). **Takeaway:** the clean per-slot-drain /
pid-keying / inline-tuple wins are extracted (message-passing 2.75x this session);
the app-path remainder is the two BIG structural arcs -- the atomic Arc refcount
(this arc A, highest-leverage, confirmed) and interpreter dispatch (the JIT, an
unsafe-path lever). Both are multi-session efforts, not quick wins.

The single highest-leverage data-model cluster; flagged independently by two
lanes. Invisible to fib/sieve (they stay in immediate `i61`s) -- it only shows on
tuple/map/record/atom-heavy code, i.e. almost all real Erlang.

**METER (2026-06-30): `dreamvm-term/benches/term_alloc.rs`** -- construct +
clone/drop across tuple/record/cons/flatmap/HAMT shapes, both flip states.
Baseline: `docs/perf/runs/term-alloc-baseline-2026-06-30.md`. Headline: under
the SHIPPED `unsafe-arena` flip `clone_drop` is already a near-constant ~8.6 ns
atomic RMW for ALL boxed shapes (vs the default Box-RAII deep copy that scales
with structure: flatmap32 217 ns, nested 208 ns -- 24-25x). So the refcount RMW
is the residual clone cost the "split atomic vs non-atomic ownership" fix below
targets. The meter ALSO surfaced a tradeoff: the arena front-loads cost into
cons-heavy CONSTRUCTION (cons8 42->135 ns, nested 96->318 ns, ~3.3x) to make
clone cheap -- any boxed-payload-arena work (the second bullet) must hold that
construction line. Before/after of every fix in this cluster shows up here.

**FIRST WIN LANDED (2026-06-30):** boxed the cold giant `Boxed` variants
(`Fun` was 136 B and set the whole enum; `MagicRef` 64 B, rare). `Boxed`
136 -> 56 B (-59%, now `Ref`-bound; `Ref` stays inline -- it is hot). Construct
-31% small_tuple / -21% record5; a `boxed_stays_at_the_ref_floor` test guards
re-inflation. Detail: `runs/term-alloc-baseline-2026-06-30.md`. Remaining arc-A
bullets below (atomic refcount, boxed-payload arena, flat-tuple double-alloc).
- **Atomic `Arc` refcount on every boxed clone/drop** (`tagged.rs:544-561`,
  `:509-524`; hit via `eval_operand` `dreamvm-interp/src/lib.rs:21722`). A BEAM
  process is single-threaded over its own heap -- C BEAM terms are bare pointers
  with ZERO per-access refcount. DREAM pays an atomic RMW pair per read/move of
  any tuple/map/float/pid/ref/fun/binary. The mailbox boundary already
  deep-copies (`tagged.rs:859-895`), so only genuinely-shared off-heap
  binaries/HAMT interiors need `Arc`. **Fix direction**: split ownership
  (non-atomic `Rc`-style within a process; `Arc` only for shared off-heap), or a
  tagged shared-vs-owned bit. **L / high risk, arguably the highest-leverage
  data-model change.**
- **Only cons cells are arena-allocated** (`tagged.rs:308-322` boxed_alloc vs the
  cons arena `:366-392`). Tuples/maps/binaries/atoms/floats/bignums each get a
  separate global-allocator `Arc<Boxed>` and are reclaimed one-by-one -- never
  bulk-discarded with from-space. So "GC is cheap now" holds ONLY for
  list-spine code (sieve/ring), NOT record/map code. Consistent with the
  app-latency run reclaiming far less than C BEAM. **Fix**: extend the arena to
  boxed payloads (flat header + inline payload, OTP-style). **L, the largest arc.**
- **Tuples double-allocated** (`tagged.rs:174` `Tuple(Vec<Term>)`): a 2-tuple =
  two allocations (the `Box<Boxed>` + the inner `Vec`) + two pointer-chases.
  C BEAM lays a tuple flat (arity word + inline elements, one bump). This is the
  `~23%` `try_fold`/`from_iter` on the pingpong copy path (`deep_copy_boxed`
  `tagged.rs:873-877` rebuilds the tuple's `Vec` on every message send). **Fix**:
  inline small-tuple storage or a flat arena tuple. **M-L.**
  - **STATUS CORRECTION 2026-07-02 (later the same day): RE-LANDED.** The
    revert story below is the morning's state; the increment was re-landed in
    the afternoon pingpong session (`perf(term): inline small-tuple storage
    (arc A)` + the locked `smallvec` dep) on its own merits (killing the tuple
    copy's inner Vec) once the profile attribution was redone with frame
    pointers. `Boxed::Tuple(TupleElems)` with `TupleElems =
    SmallVec<[Term; 4]>` IS the current tree; `smallvec` IS a workspace dep.
    The paragraph below is kept as the measure-first lesson only.
  - **ATTEMPTED + REVERTED 2026-07-02 -- the increment is CORRECT but the
    attribution was WRONG (measure-first caught it).** Implemented
    `Boxed::Tuple(SmallVec<[Term; 4]>)` (smallvec vetted lock dep; 40B, under the
    56B `Boxed` bound). The blast radius was exactly as scoped and SMALL: it
    compiled clean WORKSPACE-WIDE with only 4 boundary edits -- `ReprView::Tuple`
    is a slice (the ~1847 read sites are transparent to SmallVec via deref),
    `ReprViewMut::Tuple` is 4 sites, `ReprOwned::Tuple` kept as `Vec` (126 sites
    untouched, converted at the edge with `from_vec`/`into_vec`). Differential vs
    OTP clean. **BUT it delivered ZERO pingpong win (2065 -> 2080ms, noise).**
    Re-profiling showed the ~23% `try_fold`/`from_iter` is STILL there and STILL a
    `Vec::from_iter` -- the tuple copy dropped to ~0.4% (SmallVec), so **the hot
    `Vec<Term>` build is NOT the tuple copy.** My attribution ("the `{ping,self()}`
    copy rebuilds the tuple's Vec") was wrong. Reverted (no measured benefit + a
    dep + a latent `to_owned` alloc regression = does not earn its place). **NEXT
    TIME, attribute FIRST:** the release binary's dwarf unwind is too shallow to
    name the `.map(deep_copy_word).collect::<Vec<Term>>()` caller; it is NOT
    `deep_copy_boxed`'s tuple arm (SmallVec now), NOT `arena_kernel.rs:202` (an
    in-place `visit`, no alloc), NOT `put_tuple` (`with_capacity`+`push`, not
    `collect`). Build with `RUSTFLAGS=-Cforce-frame-pointers=yes` (or a debug=1
    profile) and `perf --call-graph fp` to name it before touching the term repr.
### B. Refcounted / sub-binary binaries -- every slice copies [B-1 SHIPPED]

> **B-1 SHIPPED: `experiments/arc-b-refc-binaries.md`** (2026-07-02) -- `Boxed::Binary`
> is now `Arc<[u8]>`; `bs_start_match` shares the subject (zero-copy match-start); the
> bridge made `deep_copy_word` share the inner `Arc<[u8]>` (not the outer box), which
> unblocked arc A. RESIDUAL: B-2 offset-sharing byte-aligned sub-binaries (`binary:part`
> / `split_binary` still copy the slice). The rest of this section is the original
> analysis.
DREAM has one whole-byte binary repr, a uniquely-owned `Vec<u8>` (`tagged.rs:168`,
`term.rs:1115`) -- no OTP-style refc ProcBin. Flagged by two lanes.
- Every byte-aligned sub-binary (`binary:part`, `split_binary`,
  `<<_,Rest/binary>>` result) COPIES bytes where BEAM returns a zero-copy view
  (`term.rs:1150` `data[start..end].to_vec()`). Sub-byte sharing exists
  (`bit_binary.rs`, `Arc<[u8]>`); the plain binary is the odd one out.
- `bs_start_match` copies the WHOLE subject twice on every match start
  (`dreamvm-interp/src/dispatch/binary.rs:121-122`: `bytes.to_vec()` then
  `Arc::from`). A 1 MB binary parsed field-by-field pays a 1 MB copy per
  `bs_start_match`. **S** to collapse the double-copy to one `Arc::from(&bytes)`;
  **L** for the full refc-binary arc (give `Boxed::Binary` an `Arc<[u8]>` backing,
  thread through sub-binary / match-context / ETF / NIF / ETS-key / send).
  Mirrors OTP's `ONHEAP_BINARY_LIMIT=64` (DREAM already names it `tagged.rs:852`).
- Large-message send deep-copies the payload (`process.rs:2362-2391`,
  OTP-faithful) -- refc binaries let >64B binaries move by refcount, not copy.

### C. ErlPid local-identity keying -- stop hashing the node string
`erly_symbols::Pid` hashes content-based and its first field is the node `Atom`
(`Arc<str>`, content-hashed) -- so EVERY `processes.get`, `in_queue.insert`,
`pool.wake`, run-queue op SipHashes the full node name (13+ bytes) on top of the
12 cheap id/serial/creation bytes. The per-slot prologue alone does ~5 such
lookups. Local processes have an INVARIANT node -- key the per-scheduler-local
tables by the local `(id,serial)` packed into a `u64`; cross-node/dist maps stay
full-pid.

**ProcessTable done -- LANDED 2026-07-02 (`perf/local-pid-key`).** `perf` of the
pingpong gating class (message-passing, +S1, the v0.7 exit-criterion baseline)
showed ~45% of CPU in `ProcessTable` hashing: `sip::Hasher::write` ~19% (the node
`Atom`) + `get`/`get_mut` ~18% + `hash_one` ~8.5%. Fix: `LocalPidMap`, a
`HashMap<u64, Process>` keyed by `(id) | (serial << 32)` with an identity hasher
(`table.rs`). **id MUST be in the LOW bits** -- hashbrown selects the bucket from
the hash's low bits, and with the identity hasher the hash IS the key, so putting
`serial` (usually 0) low collapses every live pid into one bucket (an early
version did exactly that and only got half the win). Call sites are unchanged
(`LocalPidMap` takes `&ErlPid` and converts internally); the full pid is
reconstructed from `Process.pid` for iteration. Sound because the local table
holds only local-node/current-creation processes, so `(id, serial)` is a
collision-free identity. **Measured: pingpong 400K +S1 4686ms -> 2593ms (1.81x;
vs OTP 167ms, 28x -> 15.5x)**; `sip::Hasher` 19% -> 3%. Differential vs OTP
(register/whereis/monitor/DOWN/is_process_alive) byte-identical at +S1 and +S4.

**Pool done -- LANDED 2026-07-02 (same `perf/local-pid-key` arc).** The run
queue's `in_queue` set + `pool.tasks` (`pool.rs`) now key by the packed
`(id,serial)` `u64` with an identity hasher (`PoolPidHasher`), mirroring
`LocalPidMap`. **No node gate needed** -- unlike the BIF-facing ProcessTable, the
pool is scheduler-internal: foreign-node pids are routed to dist before reaching
it, and sibling-owned pids are still local-node with a node-unique `(id,serial)`
(shared pid generator), so a correct caller only ever passes local pids, for which
`(id,serial)` is already collision-free. `in_queue` is a pure membership set (never
iterated) so the `u64` key needs no reconstruction; `task_pids` (debug-only)
rebuilds pids from `Task.pid`. Validated by the full dist/cluster/steal/fairness
suite (632/0 modulo one env-flaky job-control test that passes 3/3 isolated).
Measured bonus: pingpong 2290->2075ms AND parscale +S8 687->567ms (the pool is
hot under spawn-heavy compute too). **Still open:** the cross-sched routing maps
(`cross_sched.rs`) -- those CAN carry remote pids (they route across nodes), so
they need the node kept in the key or a gate, unlike the pool.

**After the ProcessTable fix, the post-fix pingpong profile (+S1, 2290ms, 13.7x
off OTP) is now dominated by:** a hot `try_fold`/`from_iter` ~23% (a `Vec<Term>`
build on the send/mailbox path -- the `{ping,self()}` message deep-copy rebuilding
the tuple's backing Vec; this is arc A's flat-tuple lever, the biggest single
addressable chunk), `run_one` ~11% (slot prologue -- the redundant-`table.get`
papercut lives here but the calls are borrow-interleaved, a delicate refactor),
and residual pid-hashing ~4% (the pool/in_queue maps above). The big mover is arc
A flat tuples; the rest are smaller/riskier.

### D. ETS keyed-select cliff + match-spec recompilation
The Phoenix.Registry / PubSub / mnesia keyed-select path.

**Hash backend LANDED (distinct from the keyed-select lever below):** the
set/bag `HashMap` hash backend switched SipHash to FxHash (criterion insert
-9.9%). Deterministic; iteration order is unspecified on both OTP and DREAM,
and DREAM is single-tenant so there is no HashDoS surface. Operation-level
win; does not surface on the dispatch-bound ledger rigs.

- `ets:select`/`match` copied the WHOLE table out (`tab2list()` -> per-object
  `copy_into`) with NO bound-key fast path. **`select/2` bound-key fast path
  LANDED (2026-06-30, `perf/ets-keyed-select`):** `MatchSpec::bound_key(keypos)`
  detects a spec that pins the key position to a ground literal (the
  Phoenix.Registry `[{ {Key,'$1'}, ... }]` shape) and `select/2` then does a
  single `t.lookup(&key)` (O(1) hash / O(log n) tree) instead of an O(n) scan +
  copy. Behavior-identical (the bucket is the complete candidate set; guards/body
  still run); proven by unit tests across set/bag/guard/absent-key + var-key
  fall-through. The fast path now covers the ENTIRE `/2` keyed query+delete
  surface: `select/2`, `select_count`, `select_reverse`, `select_delete`
  (drains only the bucket, prunes the emptied key so the O(1) `item_count`
  invariant holds), and -- via delegation to `select`/`select_delete` --
  `match/2`, `match_object/2`, `match_delete`, AND `select_replace` (keyed
  in-place replace -- touches only the bound bucket). The paginated `/3` surface
  (`select3`/`select_reverse3`, plus `match/3`/`match_object/3` routed through
  `select3`) **LANDED 2026-07-01 (`perf/ets-keyed-select`):** same keyed
  candidate selection narrows the continuation snapshot before pagination, with
  a drain-and-compare regression test proving byte-equality with the
  non-paginated `select/2` oracle (LOW value -- a keyed result is 1 object for a
  set, so pagination rarely engages -- but it completes the keyed fast-path
  surface across the WHOLE select family with no remaining scan-everything keyed
  path). The ordered_set key-RANGE fast
  path LANDED 2026-06-30 (`MatchSpec::key_range` + `Table::range_objects`):
  guards bounding the key var (`>`/`<`/`>=`/`=<`, either operand order, or the
  explicit `{is_integer,Key,Lo,Hi}` form) drive a BTree `range` scan instead of a
  full scan -- the mnesia/ordered_set range-query win. SOUND because the BTree
  orders by the SAME BEAM term order the guards compare in, so `Key >= Lo` maps
  exactly to `range(Lo..)` (wider-range cases stay correct -- the spec
  re-filters; the range is only a candidate-narrowing). Wired into
  `select`/`select_reverse`/`select_count` (+ `match`/`match_object` via
  delegation), hash tables fall through to scan; tests cover detection,
  closed/open/is_integer ranges, and the hash fall-through.
- The "compiled" match-spec stores the SOURCE term, not a program, so
  `select`/`match` re-parse the spec every call. OTP compiles once. **LANDED
  2026-07-01 (`perf/ets-keyed-select`): per-scheduler compiled-spec memo.**
  Context: the keyed fast path removed the O(n) scan that used to hide the
  re-parse; a bench (`benches/ets_ops.rs` `match_spec`) then measured the
  re-parse at **~41% of a keyed query** (`compile_only` ~162ns / `lookup_floor`
  ~165ns / `keyed_select` ~398ns). `compile_match_spec_cached` (match_spec.rs)
  memoizes the parse in a `thread_local!` MRU cache (cap 16) keyed by STRUCTURAL
  spec equality (`Term: PartialEq`), wired into select/select3/select_reverse(3)/
  select_count/select_delete/match_delete/select_replace. **Measured result:
  keyed_select ~398ns -> ~288ns (~1.38x)** -- the residual vs the ~1.7x ceiling is
  the structural-`==` cache-lookup cost, the price of correctness-by-equality.
  Correctness: `compile_match_spec` is a PURE function of the spec term (caller
  pid + keypos enter later at the call site), so a program from a
  structurally-equal spec is identical, and a miss always falls through to a
  fresh compile -- the only failure mode is a false hit, precluded by a correct
  structural `==`. **Move-safety (the subtle part -- and the WORKSPACE test earned
  its keep here):** the cache key is an `OffHeapTerm` -- the spec `detach`ed into
  the table-owned off-heap arena, the SAME primitive ETS/persistent_term storage
  uses -- and the program is compiled FROM that off-heap copy so its `Literal`
  clones share only off-heap cells the entry keeps alive. The FIRST attempt used
  `OffHeapScope` + `spec.clone()`; that passed dreamvm-ets's own (flip-OFF) tests
  but ABORTED `application_deep_conformance` under `unsafe-arena` (the moving
  collector, the `dreamvm` crate default): `clone` there is a WORD-COPY that
  SHARES process-heap cells (the scope only redirects `cons` allocation, not
  `clone`), so the cached key dangled after the owning process GC'd -- the panic
  was a stale key word reused as the ASCII bytes of a later `"close"` binary.
  `OffHeapTerm::detach` (= `copy_into(Arena::off_heap())` + a `debug_assert_
  off_heap` tripwire) is the fix: durable under BOTH flips, and it would have
  caught the bug AT the store. Thread-local => no lock, no cross-scheduler
  contention. Tests: `Rc::ptr_eq` hit proof, no cross-contamination across
  interleaved distinct specs, eviction recompile, all 387 existing ETS behaviour
  tests transparent, AND a clean full `cargo test --workspace` (0 FAILED / 8748
  passed) under the moving collector. The compiled-ref path (`match_spec_run`/
  `match_spec_compile`) is left uncached (low-traffic; already compile-once).

### E. Lock-free atom-table read path
Each of 16 shards is an `RwLock<ShardState>`; even the "already present" fast path
takes `shard.read()` (`dreamvm-atom-table/src/lib.rs:162-179`) -- an atomic RMW +
fence per resolve, on the dist `REG_SEND` decode + every atom-touching BIF +
every `'DOWN'`/`process` build. **M-L** under multi-scheduler atom/dist load.
arc-swap / seqlock / hazard-pointer read path so steady-state resolves are
wait-free. (The roadmap already names this as the hazard-pointer rewrite trigger.)
Measure AFTER steal/spawn-placement come back on, or it reads as flat.

**Complementary hash-path win LANDED:** the shard-selection + `by_name` map
hash backend switched SipHash to FxHash (criterion: intern -36.5%, lookup
-32.6%). Operation-level; does not surface on the dispatch-bound ledger rigs.
This is the HASH cost, distinct from the `RwLock` read-path lock cost this
section targets (still open).

## Medium, self-contained

- **ETS concurrency backends: `read_concurrency` now honoured for the hash
  backend (LANDED 2026-07-06, branch `perf/ets-read-concurrency`); `write_concurrency`
  still inert.** Every table used to be one `Arc<RwLock<Table>>` (outer) over a
  `RwLock<TableBackend>` (inner), and the flags were accepted-but-inert. The
  branch made `read_concurrency` MEAN something for `set`/`bag`/`duplicate_bag`:
  the registry now holds `Arc<Table>` (no outer read lock on the hot path;
  `access` is a lock-free `AtomicU8`, `owner` a `RwLock` only `private`/`give_away`
  touch), and a `read_concurrency` hash table uses a 16-shard `RwLock<HashMap>`
  backend so keyed reads take one per-shard lock. Measurement-first: a
  spawn-free barrier-pool criterion bench (`benches/ets_read_concurrency.rs`)
  showed reads serialized on the inner lock (~24% `RwLock::read_contended` at 32
  readers, zero scaling), then on the outer lock (~21% after inner sharding).
  After both fixes, a `read_concurrency` `set` table runs ~1.9x faster than a
  plain one at 32 readers (25 vs 13 M lookups/s), no single-reader overhead.
  Profiling residual: the per-shard lock acquire (~37% `Shards::read_shard`) and
  `resolve`-by-name SipHash (~17%, partly a bench artifact -- real code resolves
  by ref). `ordered_set` keeps single-lock `BTreeMap` (sound sharding by hash is
  a separate item). `write_concurrency` / CATree remains the open backlog item.
  NOTE the tid_term UAF lesson (arc-A): anything stored in the process-independent
  registry and cloned by schedulers must be an ATOMIC box. The `read_concurrency`
  work kept that discipline (the tid ref is minted via `with_shared_boxes`).
- **`call_ext` BIF resolution allocates two `String`s per call** to key a
  `HashMap<(String,String,u32),_>` (`bif-erlang/src/dispatch.rs:493-496`,
  `process.rs:10743`). The `gc_bif`/`bif` path is already clean (pre-resolved u32
  -> bare `fn`). **M** -- intern the MFA to a cached index on the `ExtFunc`
  operand. Plus the `call_ext` arg list heap-allocs a `Vec<Term>` per call
  (`lib.rs:15562`) -- **S**, SmallVec/stack arrays.
  - **LANDED (branch `perf/call-ext-mfa-intern`):** `ExtFunc::bif_ref` caches
    the static-table `BifRef` at IR-lowering time (`BifResolver::resolve_static_bif`,
    a new trait method that excludes process-BIF sentinels). `dispatch_resolved_mfa`
    reads the cached index for `call_ext`/`call_ext_only` and skips the per-call
    `BifTable::lookup` (no String alloc, no HashMap probe); apply/dynamic pass
    `None` and use the lookup. The two `dispatch_resolved_mfa` hot arms
    (static-BIF + process-BIF) also build `args` as `SmallVec<[Term; 4]>`
    (inline for the common arity-0-4 BIF surface), eliminating the per-call
    `Vec<Term>` heap alloc. Measured via
    `crates/dreamvm/examples/callext_bif_probe.rs` under LD_PRELOAD
    `malloc-count.so` (600k BIF call_ext resolutions): 3,608,916 -> 1,808,916
    mallocs, a delta of exactly 1,800,000 = 3 mallocs per call (2 String keys
    + 1 args Vec). The criterion `jit_call_paths` `callext_bif` leg is the
    directional wall-clock signal (~3-13% per-call reduction in `--quick`
    mode, needs quiet-host A/B); `scripts/perf-throughput.sh` `callext_bif`
    row is the DREAM-vs-OTP end-to-end ratio. Full workspace tests +
    differential oracle green.
  - **LANDED (static `erlang:++/2` early path, 2026-07-07):** the hot
    `callext_bif` static-BIF row now jumps from the cached `BifRef` to the
    shared static-BIF dispatch helper before the generic intercept chain, unless
    a debugger or interpreted-module breakpoint is active. The trace
    call-count fast-zero path also borrows the slot VM registry instead of
    cloning its `Arc`. Focused release A/B: `callext_bif_loop:run/2` median
    1335ms -> 913ms; adjacent user-module `callext` 222ms -> 222ms. Full
    throughput ratio: 40.29 -> 27.16.
  - **LANDED (direct static append dispatch, 2026-07-07):** the same
    statically-safe `erlang:++/2` call_ext path now bypasses
    `BifTable::dispatch` and calls a narrow direct helper after the trace gates
    and reduction charge. The helper preserves panic isolation and
    `NativeOutcome` folding. The append body also avoids heap-allocating the
    copied-left buffer for short lists. Focused release A/B:
    `callext_bif_loop:run/2` 965.3ms -> 913.8ms. Full throughput ratio:
    27.46 -> 24.67.
- **Residual `try_intercept_*` string-compare chain ahead of the BIF table**
  (`lib.rs:15402-15546`) still runs for external calls other than the
  statically-safe `erlang:++/2` path. **M-L**. Any broader module gate or
  perfect-hash split needs fresh profile evidence now that the largest static
  BIF case is closed.
- **Instruction enum was 96B wide** (`dreamvm-ir/src/lib.rs:239`, 592 variants;
  measured 2026-06-30). Root-caused: the SOLE 96B variant was `MakeFun3` (a `fun`
  expression: two `AtomIndex` at 24B each + an env `Vec`); the next tier is the
  HOT `ExtFunc`-bearing `CallExt`/`CallExtOnly` at 64B. **Branch
  `perf/instruction-shrink`**: boxed `MakeFun3`'s payload -> enum **96->72B**
  (-25%, a cold variant, hot arms untouched), with an `instruction_stays_dense`
  guard. **A/B verdict: a modest but consistent dispatch WIN** (confirmed on a
  quiet host, two careful 8s-measurement runs; a first quick 2s run had MISLED
  with a +3.6% factorial20 "regression" that proved to be pure noise -- the
  lesson: codegen-sensitive A/Bs need long measurement on a quiet host). Robust
  result: **fib28 -1.7..-3.5% and list_walk -2.0..-4.3% IMPROVED** (instruction-
  stream-heavy dispatch genuinely benefits from the denser stream), factorial5/
  factorial20 neutral (noise-dominated +-2%, tiny loops fit L1 regardless),
  call_resolution scan/cache neutral -- ZERO consistent regressions, plus the
  systematic -25% loaded-module footprint. The branch did not survive to main
  (re-attempt candidate: the win was real on the A/B but never landed; redo as a
  perf-experiment branch when the dispatch-stream density lever is in scope). The
  DEEPER systematic lever underneath is
  `AtomIndex` = 24B (`atom_index.rs:57`: a 16B `Atom`/`Arc<str>` + an 8B packed
  index): it sets `ExtFunc` (56B) and every atom-bearing variant, so shrinking it
  (drop the `Arc<str>`, recover via the table; equality already has the packed
  bits) shrinks many variants at once WITHOUT per-variant codegen perturbation --
  but that touches the `erly-symbols` identity wrapper (ADR 0004 territory).
  Interning `Operand` literals to u32 is the other sub-lever.
- **Per-instruction `CostModel::cost()` is a second full 592-variant match** on
  the hot path. Two non-invasive variants were measured and rejected:
  a precomputed sidecar cost vector improved `fib28` but regressed
  `list_walk` and call-resolution cache rows, while a hot/cold cost split
  regressed `fib28`. Still open only if the reduction charge is folded into
  dispatch arms without perturbing the hot match layout. **M-L**
- **`select_val` large dense-small-integer tables are INDEXED in current
  code.** The linear scan remains for small, sparse, and non-integer tables.
  Generic `HashMap<Term, Label>` indexing was measured and rejected; `Term`
  hashing was slower than scanning 64 small integers. Remaining opportunity:
  a measured sparse/non-integer strategy, if protocol/state-machine code shows
  it hot. **M**
- **`Process` hot-record residuals** are now the true remaining target, not the
  original all-inline cold cluster. The rare-state waves moved suspend / io /
  monitor-link / rand / purge / introspect-reply state, then the two bridge
  queues (`pending_pdict_writes`, `pending_introspect`) onto
  `ProcessRareState`; `Process` is down to 832 B under `unsafe-arena`. Any
  follow-up should profile the still-inline trap / apply-fun / receive-timer /
  group-leader / initial-call fields before another hoist. **M**
- **Inbox signal-count and signal-floor scans** are CLOSED in current code:
  `Inbox` carries `signal_count` for O(1) `signal_len` / `signal_is_empty` and
  `signal_floor` so queued-signal drains skip converted message prefixes. The
  old O(n) scan note is stale; only new signal work should be backed by a fresh
  profile.
- **Per-slot `ProcessBifCtx` output Vecs** LANDED for `wakeups` /
  `signal_wakeups` and the cold code-change queues
  (`loaded_modules` / `deleted_modules`): per-scheduler scratch buffers are
  seeded into each slot's `ProcessBifCtx` via `mem::take` and handed back after
  the post-dispatch loops drain them with `.drain(..)` (capacity reused, order
  byte-identical). See `experiments/process-bif-context-setup.md` (Result).
  Measured wakeup leg via malloc-count slope: pingpong 17.0 -> 15.0 /
  round-trip (exactly -2), gs_pingpong 120 -> 118 (same -2 buried in noise);
  wall-clock needs a quiet host. The code-change leg is correctness-validated
  through the sched code-loading and purge suites, but is too cold for the
  pingpong malloc slope. REMAINING legs in the same family still open: the
  per-slot module-registry and `init_args` lock reads + `Arc` clones (the
  generation-stamped-snapshot / cached-handles / lazy-rare-context legs of the
  experiment doc), and the `ArcSwap` trigger armed for the module snapshot. The
  old `spawn_requests` Vec was dead context plumbing and has been deleted.
  **S-M (remaining).**
- **Cross-scheduler inbox is a single `Arc<Mutex<Vec>>` per destination**
  (`cross_sched.rs:787-797`) -- all-producers-to-one-lock funnel once +S scales.
  **M-L** -- lock-free MPSC. (Distinct from the migration-FIFO decoupled-delivery
  work; measure after steal is back on.)
- **ETF codec round-trips through a full intermediate `erly_etf::Term` tree**
  (`dreamvm-etf/src/codec.rs:677,766`) -- a second copy of the term tree per
  `term_to_binary`/`binary_to_term`. **L** -- a `Term`-native codec; trades
  against the deliberate single-conversion-home layering, measure first.
- **Remaining per-bit `BigInt` readers adjacent to the u64 bit-field fast
  path are CLOSED in current code.** The `<=64`-bit integer extract/construct
  fast path landed first (`experiments/binary-u64-fastpath.md`: `u64`-register
  readers/pushers, 19-67x extract / 1.7-3.6x construct vs the BigInt
  reference, byte-identical). The follow-on moved `get_float`, `match_eq` for
  `<=64`-bit literals, and `match_bytes` chunk compares onto the same u64
  reader. The per-bit BigInt reader remains the retained reference and the
  required path for integer fields wider than 64 bits. Reopen only with a fresh
  profile in a wide-field workload.

## Cheap papercuts (bundle as one low-risk pass, gen_server-throughput A/B)

- **`is_atom_named` / `is_atom_named_idx` lock-cache papercut is CLOSED in
  current code.** The helpers now compare through
  `AtomIndex::atom().as_str()` and share the same `Term` wrapper path,
  removing the bif-local `OnceLock<Mutex<HashMap>>` and per-name allocation
  from process option and flag checks. The 2026-07-02 armed-lock retirement
  measured the atom table flat; this follow-up retired the separate BIF-local
  lock path.

- Binary construction grows the `Vec` per-segment (`dispatch/binary.rs`
  `create_bin`, `BinaryBuilder::new()`). The opcode's `alloc` operand is NOT a
  usable capacity hint: verified against OTP `bs_instrs.tab` (`i_bs_create_bin`)
  and the DREAM IR, `alloc` is a GC heap-WORD figure for `$test_heap` -- the
  binary's own payload is `alloc += heap_bits_size(num_bits)` added at RUNTIME,
  where `num_bits` is computed by summing the segments. So the real capacity hint
  needs a segment size pre-scan (what OTP does to get `num_bits`), which is not a
  behaviour-identical one-liner (dynamic sizes eval operands + can raise
  system_limit) and overlaps the segment-eval codec path. **S->M** if scoped
  as a real pre-scan, not the `alloc` misread.
- Double-clone of BIF args (interp -> slice, then `#[bif]` shim -> inner params,
  `bif-macro/src/lib.rs:763`). **M** -- inner fns take `&Term`.
- ETS `info(size)` counter work is CLOSED in current code. `Table` now
  maintains an exact object count on insert, delete, select-delete, and clear,
  so `item_count` is an atomic load for every table type. Cursor `next`/`prev`
  still needs a separate pass: hash-backed traversal is O(n) per step, which
  becomes O(n^2) for a full walk. **S-M** for the ordered cursor half.
- Reusable per-scheduler GC scratch: `reclaim_dead` scans every dead young cell +
  materializes 2 Terms/cell (`collector.rs`); the rootset Vec is rebuilt per GC
  (`run_loop/mod.rs`). **S** -- thread-local clear-don't-free scratch. (The
  `Scan` `HashSet` + work-stack Vecs part LANDED via `GcScratch`; the rootset Vec
  is the UAF-critical `get_mut_with_pending_dist_roots` seam, so it needs the
  deferred defer-to-GC-branch restructure -- see the per-slot-drains section's
  `get_mut_with_pending_dist_roots` bullet -- not a papercut.)

## Re-investigation queue (2026-07-02) -- second looks at "closed" items

Candidates surfaced by a fresh code-read of the shipped JIT/scheduler work:
places where a closed item left value on the table, a documented follow-up was
never executed, or a "measure later" trigger has since been ARMED.

- **RETIRED 2026-07-02 (measured flat): the two "measure after steal-on"
  triggers.** Profiled with frame-pointer `perf` on the workloads they named:
  compute-parallel (`parscale 16/3/400K`, all schedulers) shows the atom-table
  read path at 0.07% and cross-sched delivery at 0.05%; the dedicated
  cross-scheduler BOXED-message stress (`mscheduler_stress.escript`) shows
  `Mutex::lock_contended` 0.11% + `RwLock::read_contended` 0.01% (the
  cross-sched DELIVERY work is ~2.7% -- real work, not lock contention). The
  arc-E lock-free atom-table rewrite and the cross-sched MPSC replacement are
  NOT justified by current evidence; re-arm only if a dist/atom-heavy or
  much-higher-fanout workload shows the locks.
- **+S32 pingpong p99 regression (127 -> 185ms).** Left open when #31 closed
  (it was NOT the trace-gate RMW -- the fix moved +S8/+S16 but the +S32 serving
  tail regressed). A serving-path scaling item; needs the serving-load rig task
  #32 also wants.
- **Shim/BIF clone-on-read ABI.** JIT shims `x_read` CLONE each operand
  (matching the interpreter's clone-on-read), and the `#[bif]` macro
  double-clones (interp -> slice -> inner params; the "Double-clone of BIF
  args" medium item above). Locator (2026-07-03 exit sweep): the
  `wants_process` wrapper clones every arg too --
  `build_process_wrapper_fn`'s `args[#i].clone()` -- confirm no regression
  vs a borrow for larger-arity BIFs when the NIF-1 fast-entry bench exists. Post-arc-A a process-local clone is a non-atomic
  RMW, but it is still a refcount touch per operand per call. A borrowed
  `&Term` inner ABI for the ~20 hottest BIFs (or guard-BIFs specifically)
  would remove it. Same shape as the medium item; re-ranked here because the
  gen_server profile shows `Term::clone`/`drop` still ~6% AFTER arc-A.

## Fresh attribution finds (2026-07-02 late, frame-pointer profiles)

Surfaced while retiring the armed triggers; each has a verbatim profile in the
session record and none is acted on yet:

- **LANDED 2026-07-02 (with a measurement lesson): the Result-drop-glue item.**
  The fix was a 17-site `ok_or -> ok_or_else` sweep (eager InterpError
  construction dropped on every success), NOT an enum restructure -- both
  drop_in_place symbols eliminated from the profile. BUT the wall win was ~1%
  (parscale median) against an ~11.6% symbol attribution: **sample skid on
  tiny outlined leaf functions inflates their %; treat symbol % on small
  leaves as a LOCATOR, not a magnitude -- the wall-clock A/B is the verdict.**
  Remaining named drop-glue residual: `drop_in_place<RunResult>` ~1%
  (once-per-slot scheduler plumbing; small ceiling, S if ever).
- **`FunClosure` clone 4.7% + drop 4.3% + `clone_boxed` 6.2% on the boxed
  cross-scheduler stress** (`mscheduler_stress.escript` -- the rig EXISTS and
  reproduces; an earlier note wrongly said this needs a new workload). The
  copies are the MAILBOX-BOUNDARY deep copy of fun-carrying messages -- 
  semantically required per BEAM message semantics, so the lever is arc-B-style
  SHARING: funs are immutable values, so an `Arc`-backed `FunClosure` could
  cross the boundary by refcount like `Arc<[u8]>` binaries do. THE REAL
  BLOCKER is GC design, not measurement: a closure's env holds TERMS that live
  in the owning process's heap under the moving collector, so sharing the
  closure across processes requires the env to be detached off-heap at fun
  CONSTRUCTION (the `OffHeapTerm::detach` discipline) -- which taxes every
  fun ever built to speed the ones that get sent. That is the same
  construction-vs-share trade the term-alloc meter flagged for the cons arena
  (cons8 42->135ns). Needs a design pass WITH the meter (fun-construction
  benches + a send-share bench) before any repr change; same family as the
  boxed-payload arena, likely the same eventual solution.
  **METER LANDED (2026-07-02, `dreamvm-term/benches/fun_closure.rs`, flip-ON =
  the decision input):** construct env0/2/8 = 53/60/65ns; send_copy env0 38ns,
  env8_imm 52ns, env2_tuple 79ns, **env8_tuple 204ns**. The numbers reshape the
  design: detach-at-construction taxes the COMMON case (most funs are local --
  map/fold arguments never sent) to speed the rare sent one. The better shape
  is **lazy detach at FIRST send**: the first `copy_into` detaches the closure
  off-heap and marks it shared; every subsequent hop is a refcount bump
  (~190ns/hop saved on boxed envs); never-sent funs pay zero. Design pass can
  now proceed from these baselines; the multi-hop win case is exactly
  `mscheduler_stress`'s every-worker-pings-every-worker shape.

## Pulled from the zeek review (2026-07-02)

A sibling agent's 135-doc perf brainstorm (`origin/zeek/perf-ideas`) was fully
triaged -- every doc has a verdict in `runs/zeek-triage-2026-07-02.md` (never
re-triage the branch). Eleven docs were pulled into `experiments/` with
corrections in each file's "Triage note"; the rest of the value is this queue.
None of these gate v0.7 -- they are the vetted long tail, picked up as capacity
allows.

Pulled docs (see each file): [[experiments/binary-bif-borrowed-inputs]] +
[[experiments/decode-packet-borrowed-parse]] (serving-path input borrows, the
arc-B follow-through), [[experiments/allocator-and-arenas]] (global-allocator
A/B only -- a half-day experiment), [[experiments/lists-hot-bifs]] (qlc-named
`member/2` + key* borrowed iteration), [[experiments/list-sort-and-term-ordering]]
(comparator double-walk; compat-sensitive), [[experiments/rand-seed-virtual-pdict]]
(per-draw tuple+pdict waste), [[experiments/process-bif-context-setup]] (the
run_one-prologue Arc/Vec churn; ArcSwap trigger armed),
[[experiments/password-hashing-dirty-and-marshalling]] (a FAIRNESS bug first:
100-300ms synchronous KDFs freeze the scheduler; + a likely argon2
double-compute), [[experiments/scheduler-task-process-slot-join]] (RunningSlot;
sequenced after the papercut bundle), [[experiments/jiffy-native-json-path]]
(JSON is a gated basket class -- confirm routing first),
[[experiments/live-pid-liveness-fast-path]] (`is_process_alive` global RwLock,
hit per log event).

Strong-MAYBEs left on the branch (queue, not pulled -- one line each):
- iodata-streaming: ONE shared non-recursive iolist walker + streaming
  hash/CRC/zlib + buffered `read_line` (kills byte-at-a-time reads); do when
  touching crypto/file.
- unicode-chardata-streaming: borrowed valid-UTF-8 fast path for
  `characters_to_binary`/`~ts` (skip decode/re-encode).
- wakeup-queue-batching dedup leg: only helps monitor/link/purge STORMS (fanout
  wakes distinct pids); gate on a unique-vs-total wake counter. (The
  capacity-preserving-drain leg went into the in-flight papercut bundle.)
- unsafe-arena-exact-roots: ~19%-on-sieve ceiling, but memory-safety-critical
  and already tried+reverted once. DO NOT open standalone -- the per-callsite
  liveness metadata it needs is the SAME infrastructure the JIT recursion-deopt
  side-table builds; add the root-verifier as a second consumer when that
  liveness pipeline exists.
- dirty-work-and-long-bifs: the dirty-CPU pool substrate (OTP has dirty
  schedulers; DREAM lacks one) -- the prerequisite for the password-hashing
  routing fix and a general fairness story for 100ms+ BIFs; scope as its own
  arc.
- erly-pg-membership-indexes: real algorithmic smells (`format!("{:?}")`-keyed
  diff sort, member-down scans every group) on the cross-node-Presence path;
  wants a pg-churn bench first.
- Serving cluster (attribution-first, post-R6-serving-rig):
  socket-port-receive-pipeline, socket-resource-registry, tls-record-data-path,
  resource-access-model -- copies/locks on the socket data path; arc-B makes
  retained receive buffers feasible; profile before building.
- persistent-term-read-path (arc-swap lock-free get), map-ordering-cache
  (`maps:keys/values` needn't sort), map-bulk-builders, timer-cardinality
  (timing wheel), phash-borrowed-traversal, port-table-ready-queues,
  numeric-conversion-micro-paths, counters-and-atomics (cached result atom),
  file-io-buffering, regex-run-pipeline, host-metadata-and-tls-caches /
  tls-pem-material-cache (PEM reparse per setup; `clear_pem_cache` is a no-op
  stub), io-formatting-pipeline, logger-backend-hot-path,
  higher-order-fun-entry / higher-order-list-drivers, identity-term-fast-paths,
  inbox-selective-receive (back-match index), process-death-cleanup (owner
  indexes), self-mailbox empty fast path, string/tuple/zlib micro-BIF
  cleanups -- all plausible, all unattributed; each needs its trigger.

The SKIP tier (profile contracts, research-VM directions, cold paths,
diagnostics) is recorded with reasons in the triage file; the
profile-contract cluster is v0.9 "beyond BEAM" material by stewardship, not
v0.7 perf work.

## Distribution: zero-copy dist send (erly, promoted from a branch 2026-07-03)

Rescued from the erly branch `perf-dist-small-msg-zerocopy` (`7454ca22`, kept --
NOT deleted) during the 2026-07-03 unpicked-branch review. Eliminates per-message
heap churn on the distribution send path with byte-for-byte identical wire output:

- **`Connection::send_into(msg, &mut out)`** (`erly-erldist/src/connection.rs`) --
  encode a dist frame directly into the caller's buffer instead of allocating a
  fresh frame `Vec`, wrapping it in `vec![frame]`, and concatenating into a new
  `out` Vec that the tokio adapter then copies AGAIN into its `write_buf` (one
  alloc + two copies per message). `send` becomes a thin allocate-and-return
  wrapper over `send_into` (compat preserved); the tokio `poll_send` appends
  straight to `write_buf` with a rollback-on-`WriteBufferFull`.
- The companion **persistent inbound `read_buf`** (reused across `poll` calls
  instead of a fresh `BytesMut::with_capacity(4096)` per reply read) ALREADY
  landed on erly main via the Jun-14 "close tokio adapter audit gaps" commit
  (`transport.rs` `AsyncDistState::read_buf`), so `send_into` is the only
  genuinely-unlanded half.

**Author's own measurement (do not re-discover):** on the 2-node small-message
throughput rig this does NOT move the ~1.5x bar -- interleaved A/B, 6 passes each,
base vs modified statistically identical (1.47x both). The 8-byte RTT is dominated
by the async round-trip machinery (oneshot hop + `select!` driver + read/write
syscalls, p50 ~16us), not the few-hundred-ns of encode allocations. So this is
**measured-null on latency**; its unproven upside is bandwidth / high-fanout
throughput (never benched) plus a standalone allocation-reduction cleanup.

**Rebase:** clean. The three touched files were last modified on erly main Jun 14
(the same audit-gaps era the branch forked from) and untouched since; the `send`
body `send_into` splits has not changed, and the `read_buf` hunks resolve to
main's already-present version. Promote to `experiments/dist-zerocopy-send.md` +
a `perf/dist-zerocopy` branch only alongside a **bandwidth / high-fanout** bench
(NOT the small-message RTT rig, which the author already showed is null).

## Where to bench first

The two clusters worth a measured campaign before the headline v0.7 levers
saturate attention:
1. **Arc-refcount + per-term malloc + flat tuples (arc A)** -- a record/map/
   tuple-allocation bench (NOT fib/sieve, which stay immediate). Plausibly the
   largest win outside the dispatch loop.
2. **ETS keyed-select (arc D)** -- a Phoenix.Registry / mnesia keyed-select bench
   over a large table.
