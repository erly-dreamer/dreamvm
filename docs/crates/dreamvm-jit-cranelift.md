# dreamvm-jit-cranelift

## VM-owned invalidation

The live JIT receives the running VM's `Arc<CodeLoadEpoch>` through the
interpreter hook. A scheduler thread's cache retains that handle for as long as
generated code can embed its atomic address. Reusing the thread for a different
or recreated VM changes the handle identity and clears the cache before releasing
the old epoch.

Every cross-module native call loads the owning VM's epoch at the call site and
deopts when it differs from the compile-time value. A load or purge in one VM
therefore invalidates only that VM's cache and generated guards. Sibling
schedulers share the epoch through their common scheduler environment.

Status: ready
Milestone: v0.4 (C1); **v0.7 -- Tier 2 type specialisation is the dispatch keystone** (ADR 0023)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Compiles `dreamvm-ir::DreamModule` functions to native code via
Cranelift's IR (`cranelift-codegen`). This is the Tier 1 JIT:
non-specialised, dynamically typed, shim-based dispatch. No guard-tree
or type-specialisation at Tier 1.

Tier 2 (type-guarded, polymorphic inline caches, consuming
`dreamvm-types`) is the **v0.7 dispatch keystone**. ADR 0017 deferred it
behind narrow-`Term`; that precondition is now MET (the `Term` flip
shipped), and the post-N3 re-measurement (the 2026-06-30 application-
latency run) puts the real-app classes at a coherent 2.9-3.9x dispatch
floor -- in template-JIT reach, the first time the ADR-0018 trigger
actually closes for a real workload. It still ships behind the
`unsafe-jit` feature with ADR-0009 >=20%-criterion evidence. Full lever
seed + sub-chunks: `docs/perf/experiments/jit-tier2.md`.

## Scope (v0.4 deliverable -- shipped)

Per plan.md C1: `dreamvm-jit-cranelift` (Tier 1, non-specialized).

### What shipped

- Cranelift IR lowering for the `DreamModule` IR subset covering leaf
  functions (no inter-function calls). The substantive operations are
  `Move`, `Allocate`, `Deallocate`, `GcBif2`, `GcBif1`, `Bif2`, `Bif1`,
  `IsEqExact`, `IsGe`, `IsLt`, `IsInteger`, `IsAtom`, the single-operand
  type-test cohort `IsPid` / `IsList` / `IsNil` / `IsNonemptyList` /
  `IsTuple` / `IsMap` / `IsFloat` / `IsNumber` / `IsBinary` (each mirrors
  `dreamvm-interp::dispatch::guards::is_*` exactly), `SelectVal`,
  `Swap`. The structural opcodes `Label`, `Line`, `TestHeap`, `Trim`,
  `FuncInfo`, `Return`, and `InitYregs` are also handled (as block
  terminators, no-ops, or Y-register init) so a leaf function compiles
  end to end.
- Shim-based dispatch: JIT emits direct calls to thin `extern "C"` Rust
  functions rather than inlining Term operations (Term is a fat
  heap-allocated enum and cannot be passed through Cranelift registers).
- Native code emission via `cranelift-jit`.
- `JitCache`: two-bucket design (compiled / interpreter-only), keyed on
  the module-qualified `{module, function, arity}` triple so the same
  `function/arity` in two modules never collides. Functions with
  unsupported opcodes fall back permanently to the interpreter.
- `run_or_interpret`: unified entry point that compiles on first call and
  routes to native or interpreter thereafter.
- `unsafe-jit` Cargo feature gate, **DEFAULT-ON in the shipped binary as of
  ADR 0024** (2026-07-03; the evidence gate -- compute multiples, the recursion
  correctness gate, the acceptance battery green on the JIT binary -- was met).
  Per ADR 0009 compilation is always safe; only execution requires the gate.
  The flag now exists for OPT-OUT (`--no-default-features` gives the pure
  interpreter build).
- Integration tests: 24 tests -- 17 in `tests/compile_and_run.rs`
  (compilation, fallback, cache invariants, `FunctionNotFound`, the
  Y-register deopt pre-scan, function-slice boundary, module-qualified
  cache key, scratch-slot isolation, `select_val` exact-equality) and 7
  interpreter-vs-JIT equivalence tests in `tests/equivalence.rs`. Plus 3
  cache-key unit tests in `src/compiler.rs`. One further
  `unsafe-jit`-gated test (`heap_term_survives_register_move_chain`)
  moves a heap term through the native register shims to pin clone-on-read
  ownership.
- Criterion benchmark: `arith_jit` bench measuring JIT vs interpreter for
  `arith:add/2` (a genuine Tier 1 leaf function).

### Design decisions (C1)

**Reduction counter:** `JitFrame::fcalls` is initialized to 4000 and reserved
for scheduler preemption. At Tier 1, leaf functions return fast enough that
preemption during a single JIT'd call is not a correctness concern.
Decrementing `fcalls` in every shim call and checking it would add overhead
without a measurable benefit at this tier. The field is not actively
decremented at Tier 1; wiring it up and checking it lands at Tier 2 (v0.5)
when call depth and latency make preemption meaningful.

**Stack-map granularity:** Per-basic-block. Safe points are emitted at
basic-block boundaries (every label target). Trade-off: GC latency up by
single-digit microseconds vs code size down. Acceptable at Tier 1.
Per-call-site stack maps defer to Tier 2 with benchmark evidence.

**Supported opcodes at Tier 1:** Leaf functions only (no `Call`,
`CallOnly`, `CallExt`, or `CallExtOnly`). Functions containing any
unsupported opcode fall back to the interpreter. The deopt path is a
first-class feature: `JitCache::is_interpreter_only` tracks the decision
and prevents recompilation attempts.

### Tier 1 success criterion

`arith:add/2` (leaf arithmetic function) compiles to native code and
`run_or_interpret` returns the correct answer. `factorial/1` falls back to
the interpreter (contains recursive `Call` opcodes) -- this is expected
and correct.

The <=2x C BEAM `beam_asm` criterion applies to functions that do compile
at Tier 1. Benchmark comparison deferred until `unsafe-jit` is enabled
in CI with evidence. The compilation path (Cranelift IR generation) is
exercised and correct without the feature gate.

### v0.7 S3a: non-tail `Call` inlining (landed, behind `unsafe-jit`)

`compile_one` no longer rejects every `Call`. A call-bearing HEAD now compiles
by INLINING the transitive closure of its inlinable local callees into ONE
native region (S3a inter-function inlining, `docs/perf/experiments/jit-s3-inter-function-inlining.md`).
The per-instruction loop is the re-entrant `emit_instrs`, which recurses at a
`Call { label }` (resolved via a per-module `label -> FunctionIr` reverse map),
namespaces label blocks by inline-instance id, and turns an inlined callee's
`Return` into a `jump` to the caller's continuation block. Region formation is
gated by `region_inlinable` (an `S3_INLINE_BUDGET` instruction cap,
whole-region rejection on any non-inlinable op -- no partial regions). NOTE:
self/mutual recursion is NO LONGER rejected -- a head on a local recursion SCC
compiles in RECURSION MODE (`recursion_scc` + `compile_scc`, Shape-1
unwind-to-interp; see the "recursion" section below); the old cycle-guard-
rejects-recursion framing is retired. The rejection set (`unsupported_name`, threaded the
compiler's `bif_table`) also rejects any `Bif1`/`Bif2` whose `BifRef`
`is_pdict_bif` (`erlang:get/1`, `erase/1`, `get_keys/1`, `put/2`): those are
served by `dreamvm-interp`'s process-dictionary intercept, which reads the live
process pdict, and the `shim_bif1`/`shim_bif2` dispatch has only a `BifTable`
handle -- compiling one would reach the pdict BIF's misroute stub
(`error:dream_pdict_misroute`), a JIT-only correctness divergence. Rejecting keeps
the region interpreter-only, which serves the pdict correctly. (`Bif0` for the
zero-arg pdict forms and `Bif3` are already rejected; no pdict BIF is a `gcbif`.) Register-transparent: no shim changes (Y-registers
are top-relative, so a callee's `Allocate`/`Deallocate` nest above the caller's
frame). Deopt stays whole-region re-run-from-args (S3a keeps the region pure).
Same-module `CallOnly` (tail) now ALSO stays in JIT (see "S3e" below); `CallExt`
(cross-module) remains deferred. S3a ALONE was a
null vs the ADR-0009 20% gate (region time flat in K, but the head's per-entry
seam re-entry dominated). The follow-on **per-entry scratch reuse** in
`execute_jit` (a per-thread `JIT_SCRATCH_POOL` free-list recycling the
region-local `y_stack`/`call_stack` instead of a per-call malloc+`Box`,
behaviour-identical -- NOT the S3b process-owned Y) killed ~44% of the ~2 us
per-entry cost and FLIPS the verdict: region-vs-interp now clears >=20% at
realistic K (K=4: 27% faster, K=8: 48%). The residual ~1.1 us/entry is
the budget-A/B swept by HEAD SIZE (the truer measure) then showed the JIT is
**1.6-3.7x FASTER than interp at realistic head sizes** (M=256 ops = 3.7x) -- the
tiny-head 20% number undersold it, drowned in a ~40us `call_function` setup floor.

**S3d (native JIT->JIT call) LANDED + measured NULL (2026-07-01).** Built correct
(47 equivalence tests incl. transitive-purity reject + deopt-in-native-callee re-run;
compile-graph with structural callee keep-alive, no cache-eviction UAF). But a
runtime NULL: inline (budget-bump) beats native-call ~10% at every realistic size,
and the earlier "~1.1us structural seam" was CONFOUNDED by the ~40us floor -- the
removable seam cost was the per-call alloc, already banked by scratch-reuse. The real
wall is Tier-1 SHIM EXECUTION (per-op `Term` work), which S3d cannot touch. So S3d is
kept (gated, the native-call foundation for the recursion class -- also needs S3b)
but is NOT a dispatch win; Tier-2 is the next lever.

**S3e (same-module tail calls stay in JIT) LANDED (2026-07-04).** A local
`CallOnly` (a `call_only` tail call) to a same-module, JIT-compilable target now
lowers to a native JIT->JIT tail call over the SHARED frame -- a `call` to the
target's native entry followed by an UNCONDITIONAL `return` of the callee status
-- instead of deopting the whole caller to the interpreter. Reuses the S3d ABI
(`declare_func_in_func` + shared `frame_ptr`/`ctx_ptr`, `native_map`); the emit
arm distinguishes by opcode: a non-tail `Call` continues on OK, a tail `CallOnly`
returns the callee status directly (a tail call has no continuation, and the
callee has already written the tail result to X0). SUBSET admitted: the tail
target must be pure + JIT-able + ACYCLIC over its whole transitive `Call`/
`CallOnly` tree (`plan_tail_targets` -> `native_callable`, which now recurses
tail edges via the `tailcall_recurse` mode of `region_inlinable`). The
acyclicity guard is load-bearing: a tail-call CYCLE (mutual OR self-through-a-
sibling tail recursion) would native-recurse unbounded and never charge/yield
reductions, so it is REJECTED and stays on the deopt path. A self tail call
(`call_only` to the head itself) remains the S3b native reduction-yielding LOOP
backedge, not a native call; the two coexist in one body (self-tail loop + a
general exit-clause tail call -- an equivalence test pins it). Reductions/GC:
the acyclic tail tree is loop-free -> bounded steps -> the caller's interpreter
reduction charge keeps the scheduler fair (same reasoning as leaves/S3a/S3d, no
per-call `fcalls` charge), and the shared-frame X bank is the GC root across the
call (slot-boundary-only GC, no new stack maps). Correctness: 6 interp-vs-JIT
equivalence tests under `unsafe-jit` (`tests/equivalence.rs`) -- tail-to-leaf,
the `f->g->h` tail chain, tail-call-with-base-case-return, heap-term-survives-
the-chain (GC-root liveness), self-tail-loop-plus-general-tail-call, and
mutual-tail-recursion-stays-on-deopt-but-matches (the negative pin). **UPDATE
(2026-07-06): the tail-call-CYCLE case (`p` tail-calls `q`, `q` tail-calls `p`)
NO LONGER stays on deopt -- it now batch-compiles as a recursion SCC; see the
"Tail-call cycles" section below.** What STAYS on deopt (enumerated):
`CallExt`/`CallExtOnly` (cross-module); a tail target whose tree reaches a
non-tail recursion SCC, an unsupported/impure op, or a self-tail loop; a
tail-cycle member whose body makes a cross-module call (recursion mode +
`CallExt` cannot coexist); ackermann (its `call_last` tail self-call mixes with
non-tail self-recursion, which recursion mode rejects). Perf
was NOT measured in this lane (deferred to a quiet single-lane pass).

**`unsafe-jit` is now IN CI (2026-07-01, ADR 0009 s5).** The `.github/workflows/
ci.yml` `unsafe-jit` job runs clippy + the interp-vs-JIT equivalence suite under
`--features unsafe-jit`. The layer edge from S7 wiring (`dreamvm` L7 -> this crate L8)
was fixed: the `register_leaf_jit_factory` call moved from `Vm::new` to the
`dreamvm-cli` composition root (`dreamvm` no longer depends on this crate).
**HONEST both-modes measurement (`perf-throughput.sh`, safe vs unsafe-jit,
`docs/perf/status.md`): the JIT is a NET LOSS on the classic microbenches** -- fib
~47% SLOWER, sieve ~1.7x, neutral elsewhere. Not a contradiction of the region win:
fib/factorial RECURSE and sieve LOOPS, so they cannot form a JIT region (loop-free +
non-recursive only). **SUPERSEDED (2026-07-03):** the "narrow win, net loss on
recursion/loop shapes" framing described the pre-recursion state. The JIT now
compiles self-tail loops (S3b), general self-recursion AND mutual recursion
(Shape-1 unwind-to-interp increments 1+2), with Tier-2 fixnum arithmetic +
comparison + Y-operand fast paths -- fib is 70x -> 19.3x vs OTP, win-or-neutral
on every microbench. `unsafe-jit` is DEFAULT-ON (ADR 0024). PGO adds ~11-22%
(`docs/perf/experiments/pgo-release-build.md`).

### Deferred / next

- **Tier 2 type specialisation (THE next dispatch lever).** Unbox `Term` /
  type-guarded code paths / eliminate the shim calls S3d proved are the wall.
  `dreamvm-types` gets its first live consumer. Seed:
  `docs/perf/experiments/jit-tier2.md`.
  **Cross-op accumulator lattice status (2026-07-07):** the lattice now admits
  self-tail loops when non-fixnum accumulator writes are confined to terminal
  exit paths. `lattice_eligible` is path-sensitive over the function slice and
  still rejects any path where a non-fixnum accumulator value can reach the
  self-tail backedge. Coverage lives in `tests/equivalence.rs` (constructed IR
  activation proof) and private compiler unit tests for the allowed and rejected
  scanner cases. Exact small-integer equality and small integer `select_val`
  headers are lattice-transparent, so `gc_stress:run/2` and constructed
  select-header self-tail loops now carry raw values through their loop headers.
  The lattice also has a recursion-mode segment form for non-tail recursion
  bodies: raw fixnum results are carried across straight-line segments and
  flushed before native calls / unwind edges. The real `fib/1` fixture
  activates that path, and the follow-on exact/select header lowering moves the
  focused `jit_recursion` JIT rows by about 10-38% locally. Raw integer stores
  have two profile-backed fast paths: the `shim_store_int` slow path skips the
  generic `Term::drop` when a fixnum overwrites a fixnum, and codegen now inlines
  that same no-ownership case so hot arithmetic stores do not cross the Rust shim
  boundary at all. Heap occupants and bignum promotions still use the drop-safe
  shim path. Evidence: `docs/perf/runs/jit-store-int-fastpath-2026-07-07.md` and
  `docs/perf/runs/jit-inline-fixnum-store-2026-07-07.md`.
- **S3b (loops + recursion) -- the coverage gap.** Increment 1 LANDED: SELF-TAIL
  recursion compiles as a native loop with a reduction-yield backedge (the head's
  entry-label block is the loop header; the loop body charges reductions PER BLOCK
  -- CFG-exact, so a branchy body bills only its taken arm each iteration -- and
  the self `CallOnly` lowers to `load frame.fcalls / brif <=0 -> yield` (a budget
  CHECK; the per-block charge already decremented it); `JITFRAME_YIELD` + a
  `LeafJitOutcome::Yielded` seam arm returning `InterpError::Yielded`). ~28% faster
  than interp on a self-tail accumulator loop, fair on a single scheduler, Y-empty
  fenced. See `docs/perf/experiments/jit-s3b.md`. **General/mutual recursion NOW
  LANDED (2026-07-02/03):** the Shape-1 unwind-to-interp deopt (side-table-free:
  the interp call_stack/y_stack IS the reconstruction target; spill innermost-
  first, reconstruct outermost-first; burst-clamped native self/SCC calls). Both
  self (increment 1) and MUTUAL (increment 2, `recursion_scc` + `compile_scc`)
  are native. `docs/perf/experiments/jit-recursion-deopt.md`. Residual
  increments: `young_alloc_pressure` at the backedge; loop-carried Y (a proven
  non-case for tail loops).
- **Mid-run preemption -- PROVEN yield-safe + byte-equivalent (#155).** Every
  unbounded JIT shape has a yield-safe suspension point that yields at the
  reduction budget and resumes to the interpreter's exact result: the S3b
  self-tail-loop backedge (`fcalls<=0 -> JITFRAME_YIELD`, loop state live in the
  process X bank, Y empty = GC-safe), the Shape-1/SCC non-tail recursion burst
  (budget-clamped native calls unwind to the interpreter, which reconstructs +
  resumes), AND the tail-call-cycle burst (the same SCC burst machinery, with a
  frame-less tail-call spill -- `len = 0` at a `CallOnly` -- and a
  `resume_ip = callonly_ip` so the interpreter re-executes the tail call; see
  the "Tail-call cycles" section below). The burst clamp bounds native
  machine-stack depth on all recursion shapes (each native call charges >= 1, so
  depth <= burst), so no JIT'd region can monopolise a scheduler slot. Coverage:
  a self-tail loop driven through BOTH the interpreter `Dispatcher` and
  `execute_jit` yields ~90x on a small budget and resumes identically, agreeing
  on total reductions to within one-per-yield (`tests/equivalence.rs`
  `self_tail_loop_yields_at_budget_and_resumes_equivalent_to_interp`); and the
  same loop yields across many slots through the LIVE preemptible scheduler seam
  (`tests/recursion_fairness.rs`, alongside the recursion-unwind fairness
  cases).
- **JIT inline policy -- LANDED (2026-07-02).** The `>=2x -> native-call` rule
  was runtime-suboptimal (inline beats native ~10%); the corrected policy
  (inline-when-it-fits via a pure pre-scan, native ONLY as the over-budget
  valve) shipped. The raised-`S3_INLINE_BUDGET` half was measured FLAT across a
  64x sweep on a multi-hot-function rig (`multihot.escript`) -- keep 256.
- **Same-module `CallOnly` (tail) -- LANDED (2026-07-04, S3e above).** An acyclic
  same-module tail call stays in JIT as a native JIT->JIT tail call.
- **Cross-module `CallExt`/`CallExtOnly` -- LANDED (2026-07-04, P1/P2 below).** A
  head that makes a cross-module call native-lowers it (epoch-guarded,
  hot-swap-correct). **MIXED heads (#110) LANDED (2026-07-04):** a head that MIXES
  a local same-module `Call`/`CallOnly` (inline / native call / native tail call)
  WITH a cross-module `CallExt`/`CallExtOnly` (epoch-guarded) now native-lowers
  both legs over the shared frame (see the mixed-head note below). **Tail-call
  cycles (mutual/cyclic TAIL recursion) -- LANDED (2026-07-06):** a 2+ function
  TAIL cycle (`p` tail-calls `q`, `q` tail-calls `p`) now batch-compiles as a
  recursion SCC whose inter-member edges are `CallOnly`; see the tail-cycle note
  below.

### Cross-module `CallExt`/`CallExtOnly` -- NATIVE LOWERING LANDED (P1/P2, hot-swap-correct via the epoch guard)

A cross-module `CallExt`/`CallExtOnly` from a HEAD that is otherwise a pure leaf
now lowers to a native JIT->JIT call over the shared frame, GUARDED by the
code-load epoch (P1) and resolving the callee's compiled `FuncId` from a view of
the hook's cache (P2). What lands:

- **P1 epoch guard (`emit_ext_epoch_guard`).** At each `CallExt` site the codegen
  emits an atomic load from the owning VM's `CodeLoadEpoch` and compares it to
  `epoch0`, the epoch snapshotted at compile time. If it
  MOVED, the region DEOPTS; else it takes the native path. This closes the
  CONCURRENT mid-flight reload window the whole-cache P0 clear cannot cover (P0
  only fires at the next hook entry; a native caller already mid-region on another
  thread would otherwise call the stale baked `FuncId`). Per-site (not
  whole-function-entry) because the entry check would let a bump land between entry
  and the call; per-site is where the `FuncId` is baked.
- **P2 cross-module target view (`ExtView` / `plan_ext_caller`).** The hook builds
  a `(module, func, arity) -> (FuncId, ext_callable)` view of its `JitCache` and
  threads it into `compile_function_with_ext`. A `CallExt` whose target is present
  + `ext_callable` native-lowers to that `FuncId` (same shared `JITModule`, reusing
  the S3d ABI: `declare_func_in_func` + shared `frame_ptr`/`ctx_ptr`).
- **`ext_callable` (P2 target admission).** A function is a safe cross-module
  target iff non-recursive, makes no cross-module call itself, is not an S3b
  self-tail loop, and its whole transitive same-module tree is MODULE-AGNOSTIC
  (no native-record opcode, because those shims read `ShimCtx.module`, which is
  the CALLER's module over the shared frame). The self-tail exclusion is
  load-bearing: S3b loops can return `JITFRAME_YIELD`, and a native ext caller
  has no interpreter call-site continuation to resume without spilling itself.
  `region_module_agnostic` plus the self-tail backedge scan compute this at
  compile time; stored on `CompiledFunction`.
- **Deopt is a REINTERPRET for a cross-module caller (`has_ext_calls`).** The
  epoch-guard deopt (and any Tier-2 spec-miss / raise) must re-run in the
  interpreter WITH the process `module_table` so the `CallExt` re-resolves the
  current callee (OTP late-binding); the context-free `call_function` re-run
  cannot. So `execute_jit` restores the saved args and returns `NotCompiled`, and
  the interpreter's own `op_call`/`op_call_ext` fallback re-runs the caller in
  context. Sound because the region is pure (the guard deopts BEFORE the call).
- **UAF guard (`JitCache::retire`).** A shared cache callee that the deopt backstop
  would evict is instead RETIRED (kept alive in a graveyard) until the next epoch
  clear, so a caller's baked reference to its literals never dangles.
- **Late-binding retry (`ExtCallerDeferred` / `JIT_EXT_DEFER_LIMIT`).** If a callee
  is not yet compiled when the caller first compiles, the caller DEFERS (stays
  eligible, retries) instead of foreclosing as interpreter_only -- so it
  native-lowers once the callee warms up.
- **`declare_main` unique names.** JIT function names carry a monotonic suffix so a
  RE-compile after a cache clear (every reload) does not collide
  (`DuplicateDefinition`) in the persistent `JITModule` -- a pre-existing latent
  bug that silently forced reloaded modules back to the interpreter; fixing it is
  what lets the callee re-JIT after an autoload epoch-bump.

Correctness is pinned by two tests: the isolated codegen guard test
(`crates/dreamvm-jit-cranelift/tests/callext_epoch_guard.rs` -- native call
returns the callee value, then an epoch bump makes the guard DEOPT, deterministic)
and the two-module reload test (`crates/dreamvm/tests/jit_callext_reload.rs` --
`a_caller` native-calls `b_target:val/0`, `code:load_binary` a new `b_target`, the
next call returns the NEW value; asserts the native path actually activated via
`ext_caller_lowerings()`; runs default + unsafe-jit).

**MIXED heads (#110) -- NATIVE LOWERING LANDED (2026-07-04).** A head that MIXES a
local same-module `Call`/`CallOnly` with a cross-module `CallExt`/`CallExtOnly`
now native-lowers BOTH legs instead of deopting. Admission has two independent
legs: `plan_ext_caller` validates the cross-module leg (every ext target
already-compiled + `ext_callable` in the hook's `ExtView`), and
`plan_local_natives` (with `ext_caller = true`) plans + compiles the local leg by
its existing same-module lowering (inline / native call via `plan_native_targets`
/ native tail call via `plan_tail_targets`). `region_inlinable` gained an
`ext_caller` flag that tolerates a HEAD-LEVEL cross-module call as a leaf boundary
(it lowers via `ext.fids`, not inline); deeper in an inlined callee's tree it
still rejects, so a NESTED cross-module call stays on deopt. The union of {local
native/inline targets, epoch-guarded ext targets} lowers over ONE shared frame,
each site by its existing emitter -- the cross-module leg keeps its per-site epoch
guard (hot-swap-correct), the local leg needs none (a same-module reload clears
the whole region's cache generation together). `has_ext_calls` is set from the
non-empty `ext.fids`, so a deopt (the ext guard firing, a local callee raising)
reinterprets with the process `module_table` and re-resolves the cross-module
target. Pinned by `mixed_local_and_cross_module_head_native_lowers_and_deopts_on_reload`
(`tests/callext_epoch_guard.rs`, constructed-IR: native-lowers, combined value,
epoch-bump deopt) and the `a_caller:mixed/0` leg in `jit_callext_reload.rs`
(real-`.beam`, interp-vs-JIT + hot-swap under both configs).

**Still on deopt (perf follow-ups, not correctness):** a NESTED (non-head-level)
cross-module call inside an inlined local callee (no ext context for the nested
target -- the mixed scope is head-level ext + ext-FREE local trees); a recursive /
impure local leg (recursion-mode + `CallExt` cannot coexist); a callee not
co-resident in the caller's per-thread hook cache at caller-compile time
(multi-scheduler / warmup ordering makes activation opportunistic -- separate
work). All keep the caller on the shipped deopt path -- correct, just not
accelerated.

**Bench + equivalence coverage (2026-07-06):** the native cross-module path is
now covered by a criterion bench leg AND by constructed-IR interp-differential
cases. `crates/dreamvm/benches/jit_call_paths.rs` has TWO callext legs: `callext`
(the `jit_callext_a:run/2` self-tail-loop + CallExt shape, which CANNOT
native-lower because recursion-mode + CallExt do not coexist -- the deopt-path
control) and `callext_native` (the `jit_callext_native_drv:run/1` ->
`jit_callext_native_a:hot/1` acyclic-head shape, which native-lowers K=4 head-
level cross-module CallExts to `jit_callext_b:add/2` -- the native-path leg the
batched quiet-host A/B measures). The bench workload's activation (it really
does take the native path, not a silent deopt) is pinned by
`crates/dreamvm/tests/jit_callext_native_activation.rs` (asserts
`ext_caller_lowerings()` increased). The JIT crate's constructed-IR oracle
(`tests/equivalence.rs`, module `callext_native`) has three cases --
non-tail `CallExt` with a local continuation, tail `CallExtOnly`, and multiple
`CallExt` sites in one head -- each diffing the JIT cross-module caller against
the interpreter running an equivalent same-module program (the harness has no
`module_table`, so the cross-module caller is not directly interp-runnable; the
same-module equivalent is the oracle). The real-`.beam` hot-swap oracle remains
`crates/dreamvm/tests/jit_callext_reload.rs`.

### Static `erlang:++/2` `CallExt` as a native BIF op (2026-07-07)

OTP emits ordinary list append as a static `call_ext erlang:++/2` site. That is
not a foreign user-module call, but it used to make the JIT reject the whole
self-tail loop because `CallExt` was classified only as cross-module control
flow. The JIT now recognizes the narrow cached static BIF form:

- opcode is non-tail `Instruction::CallExt`;
- opcode arity and destination arity are both 2;
- `dest.bif_ref` is populated by lowering; and
- destination MFA is exactly `erlang:++/2`.

That shape is admitted by `region_inlinable`, ignored by `plan_ext_caller`, and
left module-agnostic because it runs through the process-global BIF semantics,
not through a callee module's code. The emitter flushes any live Tier-2 lattice
state, increments `static_bif_callext_lowerings()`, and calls
`shim_append_call_ext`. The shim borrows X0 and X1, delegates to
`dreamvm_bif_erlang::dispatch_append_op_direct`, writes X0 on value-producing
success, preserves X0 for the nil-RHS `KeepLeft` lane, and subtracts the raw
append reduction cost from `JitFrame::fcalls`.

Errors deliberately deopt instead of constructing a native exception. Re-running
the original bytecode lets the interpreter's canonical `CallExt` path own
exception wrapping and stacktrace shape, matching the non-JIT path. The
activation test is the real `.beam` fixture
`static_append_callext_self_tail_loop_jit_compiles`: it asserts the loop compiles,
the static-BIF lowering counter increments, interpreter and JIT results match,
the badarg append case is preserved, and the compiled self-tail loop is not
`ext_callable`.

### Tail-call cycles (mutual / cyclic TAIL recursion) -- NATIVE LOWERING LANDED (2026-07-06)

A multi-function TAIL cycle -- `p` tail-calls `q`, `q` tail-calls `p` (the
universal OTP tail-call idiom; the `tailchain` row in the perf-parity ledger is
the single biggest measured JIT lever, ~37-58x off C BEAM before this) -- now
batch-compiles as a recursion SCC whose inter-member edges are `CallOnly`,
instead of deopting the whole caller to the interpreter. The increment reuses
the WHOLE Shape-1 / mutual-recursion substrate (batch-compile `compile_scc`,
the burst clamp, `JITFRAME_UNWIND` + `shim_spill_frame`, the interp
`reconstruct_unwind_and_resume`) UNCHANGED -- the only new machinery is the
admission scan + one emit arm. See
`docs/perf/experiments/jit-tailcall-cycles.md`.

What lands, per component (all `dreamvm-jit-cranelift`):

- **Admission (`recursion_scc`).** The SCC BFS now walks BOTH non-tail `Call`
  AND tail `CallOnly` edges. Two cycle shapes admit: a NON-TAIL cycle (any `Call`
  edge back to the head -- self or mutual non-tail recursion, increments 1/2) or
  a MULTI-FUNCTION TAIL cycle (a `CallOnly` edge back to the head from a
  DIFFERENT member). A pure SELF-tail loop (the head tail-calling ITSELF,
  `|S|==1`) is NOT admitted -- it stays on the S3b native-loop backedge path in
  `compile_one` (the tightest lowering). `recursion_admit` admits a member
  `CallOnly` (rejecting one to a non-member, or one with a non-empty live Y
  frame -- a defensive fence, since valid BEAM tail calls always clean their
  frame).
- **Codegen (`emit_instrs` `CallOnly` arm, recursion mode).** A member
  `CallOnly` lowers as a budget-checked native tail call: load `frame.fcalls`,
  branch on `<= 0` to a frame-less unwind (`resume_ip = callonly_ip`, spill
  `len = 0` -- a tail call has an empty live Y frame), else native-call the
  member over the shared frame and RETURN its status directly. A tail call has
  no continuation, so OK (the callee wrote the tail result to X0, which IS this
  function's result) and a non-OK UNWIND both propagate straight up. The caller
  has no Y frame and no continuation to record, so a callee unwind is FORWARDED
  without spilling -- only the innermost budget-spent site produces a spill
  record. The shared per-block CFG-exact reduction charge (already ON for
  recursion) bills each member's body exactly, so JIT reductions == interpreter
  reductions.
- **Fused two-member hot state (2026-07-08 follow-up).** The lowered
  two-member `jit_tailchain` shape now keeps raw `(N, Acc)` state across fused
  member labels and supported internal guard labels. The hot non-spent member
  edge no longer stores the raw args back into the X slab before the budget
  check. Instead, the spent block receives the raw args, materializes
  `X[0..arity]`, and then uses the same frame-less unwind path. This preserves
  interpreter resume at `callonly_ip` without putting cold reboxing work on
  every ping/pong hop. The focused A/B is
  `docs/perf/runs/jit-tailcycle-cold-rebox-2026-07-08.md`.
- **Native recursion seam state sharing (2026-07-08 follow-up).** Typed
  native-recursion yields now park continuation-site metadata as shared
  immutable `Arc<[NativeRecursionSite]>` state, and resume uses the parked
  metadata instead of cloning the compiled function's metadata table again.
  `execute_jit` receives metadata only for calls that can actually yield a
  typed native-recursion state. Saved entry args use inline `SmallVec` storage
  for the hot arity-1 and arity-2 rows, preserving the defensive deopt rerun
  without a heap `Vec` on those entries. The change is a small measured seam
  win, not a new dominant lever; see
  `docs/perf/runs/jit-native-recursion-seam-state-2026-07-08.md`.
- **Fused cold-exit outliner (2026-07-08 follow-up).** Typed fused
  non-tail exits now use `shim_typed_current_spill` to materialize raw X0/Y0
  and spill the current frame before the shared continuation drain. Arity-1
  and arity-2 raw tail-cycle budget exits use `shim_raw_tail_unwind` to rebox
  raw args and return `JITFRAME_UNWIND` from the cold boundary. This removes
  duplicated generated cold-exit materialization while leaving the hot typed
  state path in generated code. The change reduces generated IR and is a
  modest counter win on `fib`, with `rec_mutual` and `tailchain` instruction
  wins but cycle-neutral profiles; see
  `docs/perf/runs/jit-fused-cold-exit-outliner-2026-07-08.md`.
- **Typed fused budget aggregation (2026-07-08 follow-up).** Typed fused
  non-tail recursion now accumulates straight-line reduction charges during
  codegen and emits the raw `fcalls` decrement only when an edge observes the
  budget. Typed label branches, fused-call budget checks, spent-budget
  unwind/native-yield edges, and fused return continuation dispatch all receive
  a flushed exact budget, so the reduction accounting remains
  interpreter-equivalent while hot blocks avoid repeated generated arithmetic.
  Focused counters moved `fib:fib/1 37` 350.79 ms -> 273.85 ms and
  `rec_mutual:mf/1 36` 221.26 ms -> 190.69 ms. Generated CLIF `iadd_imm`
  counts dropped 27 -> 13 for `fib` and 51 -> 24 for `rec_mutual`; see
  `docs/perf/runs/jit-typed-fused-budget-aggregation-2026-07-08.md`.
- **Stack + scheduler fairness.** The burst clamp (`recursive` ->
  `min(fcalls, JIT_RECURSION_BURST)` in `try_call`) bounds the native
  machine-stack depth (each native tail call charges >= 1, so depth <= burst).
  On burst exhaustion the JIT returns `LeafJitOutcome::Unwound { frames: [{
  resume_ip: callonly_ip, y_frame: [] }] }`; the interpreter's
  `op_call_only` -> `reconstruct_unwind_and_resume(TailCall)` arm already handles
  it: no entry frame (tail semantics), `ip = callonly_ip`, then yield (real
  budget spent) or continue (real budget remains -> the next `op_call_only`
  re-enters native with a fresh burst). No interpreter-side change was needed.
- **Set-wide demotion.** A tail-cycle SCC carries its `scc_group` like any
  mutual-recursion SCC, so a non-budget unwind (spec-miss / raise) counts toward
  the deopt backstop keyed on the entry and demotes the whole set together (a
  compiled member can never native-call a demoted member's freed code).

Correctness is pinned by four constructed-IR interp-differential tests in
`tests/equivalence.rs` under `--features unsafe-jit`: the flipped 2-function
mutual tail cycle (`mutual_tail_recursion_compiles_and_matches_interpreter`,
shallow + deep + entry-via-the-other-member), a 3-function cycle
(`three_function_tail_cycle_compiles_and_matches_interpreter`), a heap term
surviving the cycle incl. burst unwinds (`heap_term_survives_tail_cycle`, the GC
root), and the successor negative pin
(`tail_cycle_reaching_an_unsupported_op_stays_on_deopt_but_matches`, a cycle
member with a `CallExt` rejects the whole SCC). The activation proof for the
real-`.beam` bench workload is
`crates/dreamvm/tests/jit_tailchain_activation.rs` (asserts
`recursive_scc_lowerings()` increased driving `jit_tailchain:run/1`). The
existing `bench_tailchain` leg + the `scripts/perf-throughput.sh` `tailchain`
row are the end-to-end signals (both ran entirely in the interpreter before
this; they now measure the native cycle, needs a quiet-host A/B).

The original blocking investigation is preserved below for the reasoning trail.

A cross-module `CallExt` USED TO deopt the whole region to the interpreter
(`unsupported_name` returns `Some("CallExt")` / `Some("CallExtOnly")`;
`region_inlinable` rejects them). That was the ONLY correct behaviour until the
substrate below existed. **Lowering `CallExt` to a native JIT->JIT call is a
MISCOMPILE without a hot-swap guard.** The investigation (a full trace of the
reload path) found:

1. **No module generation/version the JIT can read at runtime.** `DreamModule`
   has no version field; the interpreter's cross-module resolution table
   (`ProcessBifCtx::module_table`, `Arc<HashMap<AtomIndex, Arc<DreamModule>>>`,
   `dreamvm-interp/src/lib.rs`) is single-generation (its own doc: "the
   single-generation equivalent for v0.4"). A reload REPLACES the callee's
   `Arc<DreamModule>` in a freshly spliced table (`splice_module_table`); module
   identity across reloads is the `Arc` allocation, not a readable counter.
2. **The JIT boundary cannot see other modules.** `ShimCtx` carries only the
   CURRENT executing module + the BIF table -- not the `module_table`. The
   `LeafJitHook::try_call` seam (`dreamvm-interp`) likewise receives only the
   current `module`, `func`, `arity` -- so a compiled body has no runtime channel
   to resolve the callee module, let alone compare its generation.
3. **Reload never invalidated the JIT cache -- CLOSED (P0 landed).** The `JitCache`
   is keyed by module NAME (`AtomIndex` `Eq`/`Hash` delegate to the atom name,
   generation-insensitive BY DESIGN -- see the `cache_key` doc), and nothing on the
   `code:load_binary` / `purge` / `delete` / `on_load` path used to touch the cache,
   so a reloaded module's hot leaf kept executing the STALE compiled body. This was
   a PRE-EXISTING latent staleness gap affecting (a) the same-module leaf path and
   (b) the S7 cross-module-callee path (`try_jit_ext_leaf` / `op_call_ext`). It is
   now fixed by the `code_load_epoch` substrate (P0 below), with a RED-on-main
   regression test (`crates/dreamvm/tests/jit_reload_invalidation.rs`: warm
   `hot_reload_target:val/0` to a compiled leaf returning 1, `code:load_binary` a
   new version returning 2, assert the next call returns 2). A cross-module native
   CALLER (P1/P2) would still be a WORSE instance -- it bakes the callee's Cranelift
   `FuncId` into the caller's machine code, so it needs the per-call generation
   guard, not just cache invalidation.

**What the substrate provides (P0 landed; P1/P2 remain, in dependency order):**

- **P0 -- cache-staleness gap CLOSED.** A VM-owned monotonic `CodeLoadEpoch`
  (`AtomicU64` in `dreamvm-interp`, owned by the scheduler `Environment`)
  is bumped RELEASE-ordered AFTER the new code is installed at every module_table
  mutation choke point: the in-slot `splice_module_table` / `desplice_module_table`
  in `dreamvm-interp` (covering every `code:load_binary` / `load_file` /
  `ensure_loaded` / autoload / `code:delete` caller, which all funnel through those
  two low-level helpers) AND the authoritative `ModuleRegistry::register` /
  `::remove` in `dreamvm-sched` (the slot-end `loaded_modules` / `deleted_modules`
  drain). The `CraneliftLeafJit` hook snapshots the epoch (`sync_epoch`, called
  first in `try_call`) and CLEARS its whole `JitCache` -- plus the hotness / deopt
  counters -- when that VM's epoch has moved, so a reloaded module recompiles the
  NEW code on its next call. Whole-cache clear (not per-module) because the VM
  epoch does not name which module changed and code loads are rare. The Acquire/
  Release pairing guarantees a hook that observes the new epoch also observes the
  installed new code.
- **P1 -- per-call generation guard for the native caller.** The JIT cache retains
  the owning `Arc<CodeLoadEpoch>`, so the caller can embed its stable atomic
  address and snapshot the epoch at compile
  time and emits, at each `CallExt` site: `if code_load_epoch.load(Acquire) !=
  epoch0 { deopt }` else native-call the callee `FuncId`. Deopt re-resolves via
  the interpreter's current `module_table` -- matching OTP late-binding. The
  epoch bump must be release-ordered AFTER the new code is installed so a caller
  that reads the old epoch is genuinely calling the code it compiled against.
- **P2 -- thread cross-module compiled `FuncId`s into `compile_function`.** The
  callee's compiled entry lives in the SAME shared `JITModule` (one per
  per-thread hook) keyed by `(module, func, arity)` in the hook's `JitCache`, NOT
  derivable from the current module's `label_map`. Pass a
  `(callee_mfa) -> (FuncId, is_pure_leaf)` view of the cache into
  `compile_function` so the `CallExt` lowering can reference an
  ALREADY-COMPILED, pure-leaf callee (deopt otherwise: not-yet-compiled /
  recursive / impure / unknown). This reuses the S3d ABI
  (`declare_func_in_func` + shared `frame_ptr`/`ctx_ptr`); the guard is the only
  new codegen.

P0 landed first (the `code_load_epoch` substrate above, with the RED-on-main
`tests/jit_reload_invalidation.rs`), closing cache staleness for the same-module
leaf and S7 cross-module-callee paths. **P1 (the per-`CallExt`-site epoch guard)
and P2 (the cross-module `FuncId` view) have now ALSO landed** -- see the
"NATIVE LOWERING LANDED" section above; a native cross-module caller bakes the
callee `FuncId` into its machine code and the per-site guard deopts on any code
load, which the whole-cache-clear P0 alone does not provide for a mid-flight
concurrent reload. The reload hot-swap tests live in the `dreamvm` integration
crate (`tests/jit_reload_invalidation.rs` for the leaf path,
`tests/jit_callext_reload.rs` for the cross-module caller): the JIT crate's
constructed-IR / `call_function` harness has no `module_table`, so it cannot drive
a real `code:load_binary` -- but it CAN drive the guard's deopt branch directly
(`tests/callext_epoch_guard.rs`).

### JIT reduction accounting -- EXACT (CFG-aware per-block) for acyclic regions AND self-tail loops (#207, K3)

**LANDED. The JIT charges reductions EXACTLY -- JIT reductions == interpreter
reductions on the SAME executed path** for every acyclic region shape (leaf,
branchy, S3a-inlined, S3d native-call, S3e native-tail, cross-module `CallExt`)
AND the S3b self-tail LOOP -- including a BRANCHY loop body, where each iteration
charges only its taken arm.
The interpreter is the oracle: its main dispatch loop charges
`StandardCost::cost(instr)` against `fcalls` for every instruction it dispatches,
then yields when the budget is spent (`crates/dreamvm-interp/src/lib.rs`, the
`fcalls = fcalls.saturating_sub(cost)` before `dispatch_instr`). The JIT now
matches that per-dispatch charge on the taken path.

How it is charged (`compiler.rs`, `emit_body` + `emit_instrs` +
`charge_reductions`):

- **Per basic block, on the executed path.** Each emitted instruction decrements
  `frame.fcalls` by its `StandardCost` into the Cranelift block that will execute
  it. A `Label`'s charge lands in its OWN block (control has just branched there);
  every other instruction charges into the current block before its code. A
  conditional branch therefore pays ONLY the taken arm -- the un-taken arm's
  charge lives in a block that never runs -- so a branchy region is EXACT, not the
  earlier static both-arms over-charge.
- **Inlined + called bodies are charged.** An S3a-inlined callee is charged
  because the inline recursion emits AND charges its spliced body (fixing the
  earlier entry-sum under-charge, which summed only the head slice). A native
  (S3d/S3e) or cross-module callee charges its OWN body over the shared frame; the
  caller charges only the call instruction itself (== the interpreter's
  one-reduction call dispatch), so the total is exact without double-counting.
- **Threaded back.** `execute_jit` writes `frame.fcalls` back to the process on
  the OK/YIELD path; a deopt/exception discards it and the interp re-run charges
  its own budget (no double-charge). A zero-cost guard/comparison op emits no
  reduction arithmetic (`charge_reductions` is a no-op at cost 0), so guard-heavy
  blocks stay clean.
- **Self-tail loops (S3b) are CFG-exact too.** The loop BODY is charged per-block
  exactly like an acyclic region (`charge` is on for a self-loop head), so each
  iteration decrements `frame.fcalls` by the `StandardCost` of the instructions on
  its TAKEN path -- the backedge `CallOnly` (cost 1) included. A branchy loop body
  (an if/case with one longer arm) bills only the executed arm, matching the
  interpreter per iteration; the divergence no longer compounds. The backedge no
  longer charges the flat `iter_cost`; it only CHECKS the (already-decremented)
  budget and yields or loops back to the header. Because the `CallOnly` always
  costs >= 1, every iteration makes budget progress (never-starve holds).
- **Never-starve preserved.** Every `StandardCost` is >= 0, so the per-block
  charge still bounds the region -- a branch, inline, or loop iteration cannot
  escape charging its executed instructions.

Pinned by `tests/reduction_accounting.rs` (all under `unsafe-jit`): a straight-line
leaf (size sweep), a BRANCHY function asserting JIT == interp on EACH arm (with
the two arms deliberately different lengths, so the old static sum fails the
per-branch equality), an S3a-INLINED-callee head asserting the spliced body IS
charged, and a BRANCHY self-tail LOOP asserting JIT == interp EXACTLY over N
iterations (the counter sweeps both arms, with different per-iteration costs, so a
flat `iter_cost * N` over-charge fails the equality). The differential runs the
SAME region through a real preemptible interpreter `Dispatcher` slot and
`execute_jit` with the same seeded budget and diffs the consumed reductions.

**Still approximate by design (never-starve, not exact -- left untouched by
#207):**

- **Recursion-mode burst.** A self/SCC member call charges `iter_cost` per native
  call (the `StandardCost` sum over the member body -- an over-charging slice
  proxy). The burst driver keeps the scheduler fair by construction. This is the
  ONLY remaining consumer of `iter_cost`; it is GATED OFF from the per-block charge
  (via the `charge` flag in `emit_body`/`emit_instrs`) so it is not double-counted.

**Not yet done (workspace-wide K3 sub-project, not a JIT-local gap):** per-BIF
size-proportional cost in the shims (`BifEntry::cost` / `BUMP_REDS`-equivalent) --
the shims charge the flat `StandardCost` of the `Bif1`/`Bif2` op (1) but not a
size-proportional body cost the interpreter's `charge_post_hoc_bif_reductions`
adds for large-input BIFs. That wiring is shared with the interpreter/BIF tiers.

## Out of scope

### Out of domain

- IR construction. Lives in `dreamvm-ir`.
- Scheduling. Lives in `dreamvm-sched`.
- Type classification for specialisation. Lives in `dreamvm-types`.

## Test strategy

- Integration tests in `tests/compile_and_run.rs`:
  - `compile_arith_add_succeeds` -- JIT compilation of a leaf arithmetic
    function succeeds without the `unsafe-jit` feature.
  - `run_or_interpret_arith_add_matches_interpreter` -- result equals
    interpreter for `add(3, 4)`.
  - `factorial_falls_back_to_interpreter` -- `fact/1` (recursive) is
    marked interpreter-only; correct result still returned via fallback.
  - `jit_cache_tracks_compiled_and_interpreter_only` -- cache invariants
    verified after multiple calls.
  - `compile_function_not_found_returns_error` -- `FunctionNotFound`
    returned for absent name/arity.
  - Y-register deopt tests (Fix 1 / C1 fix-pass): `is_eq_exact_with_y_reg_operand_deopts`,
    `is_integer_with_y_reg_src_deopts`, `swap_with_y_reg_operand_deopts`,
    `is_atom_with_y_reg_src_deopts`, `is_ge_and_is_lt_with_y_reg_operand_deopt` --
    constructed-IR tests verifying that instructions with Y-register source
    operands in comparison/BIF positions are rejected pre-scan.
  - `y_reg_deopt_routes_to_interpreter_only` -- cache path test for Y-reg deopt.
  - `unguarded_bif_failure_propagates_exception` -- verifies `arith:div_/2`
    raises correctly on divide-by-zero (Fix 3 regression).
- Interpreter-vs-JIT equivalence tests in `tests/equivalence.rs`:
  `is_eq_exact_equivalence`, `is_ge_equivalence`, `is_lt_equivalence`,
  `is_integer_equivalence`, `is_atom_equivalence`, `swap_equivalence`,
  `chained_is_integer_then_is_ge_equivalence`. Each builds a constructed-IR
  function exercising one supported comparison/type-test opcode with
  X-register operands, runs it through both the interpreter (`call_function`)
  and `run_or_interpret`, and asserts the two results are identical. Under
  `--features unsafe-jit` the second path executes native JIT'd code, so the
  assertion is a genuine interp-vs-JIT differential check; a mis-lowered
  comparison branch or no-op `Swap` surfaces as an inequality. These cover the
  execution path for opcodes that were previously exercised only by the
  Y-register deopt-rejection tests.
- Benchmark: `benches/arith_jit.rs` measures JIT vs interpreter for
  `arith:add/2` (a genuine Tier 1 leaf function). Baseline: ~1x interp
  at Tier 1 shim-dispatch level. Run with `--features unsafe-jit`.

### Oracle: interpreter-equivalence, not a separate C BEAM oracle

The Tier 1 JIT re-implements interpreter semantics -- it emits direct calls
to thin shims that perform the same `Term` operations the interpreter does.
JIT correctness is therefore verified by **interpreter-equivalence
differential tests** (`tests/equivalence.rs` above): JIT output must equal
interpreter output for the same input. Because the interpreter already carries
the C BEAM differential oracle (ADR 0008), a JIT that matches the interpreter
transitively matches C BEAM.

Honest ADR 0008 classification: the JIT's output *is* observable from a
`.beam` file, so it sits in the "Required" category (ADR 0008:79-89). A
separate JIT-specific C BEAM oracle table, however, would re-prove what the
interpreter's oracle already covers, and an oracle against DREAM's own model
is circular -- exactly the rationale ADR 0008 gives for its "Optional"
category. The interp-equivalence delta is the load-bearing property, and that
is what the equivalence tests pin. This replaces the earlier "semantically
equivalent by construction; interpreter is the oracle" phrasing, which
provided false cover for the absence of any check (the implementation-bias
risk named in ADR 0008:13-17): "by construction" is not a proof, and the
equivalence tests now supply the actual verification. Aligned with
beam-compatibility.md:76-80 (every behaviour-must-match crate carries a
differential check), here satisfied via the interpreter as the differential
reference rather than a duplicate C BEAM table.

## Runtime stance

Code-generation and execution. Emits and executes native machine code.
The `unsafe` code needed for JIT execution lives behind the
`unsafe-jit` Cargo feature gate (default off) per ADR 0009. The
feature gate must be enabled with benchmark evidence before merging
any `unsafe` code into CI.

## Dependencies

- `dreamvm-ir` (path dep). `DreamModule`, IR instruction types.
- `dreamvm-term` (path dep). `Term`, `Repr`, `BifRef`.
- `dreamvm-error` (path dep). `Exception`.
- `dreamvm-bif-erlang` (path dep). `BifTable`.
- `dreamvm-interp` (path dep). `call_function` (interpreter fallback).
- `cranelift-codegen` (workspace dep, v0.131).
- `cranelift-frontend` (workspace dep, v0.131).
- `cranelift-module` (workspace dep, v0.131).
- `cranelift-jit` (workspace dep, v0.131).
- `thiserror` (workspace dep). Error type.

## Public surface

```rust
// src/lib.rs
pub use compiler::{CompiledFunction, JitCache, JitCompiler, JitError, run_or_interpret};
```

- `JitCompiler::new(bif_table: Arc<BifTable>) -> Result<Self, JitError>` --
  creates a Cranelift `JITModule` and registers all shim symbols.
- `JitCompiler::compile_function(module, name, arity) -> Result<CompiledFunction, JitError>` --
  JIT-compiles one function. Returns `UnsupportedOpcode` if any instruction
  is outside the Tier 1 support set, *or* if a supported opcode carries a
  Y-register operand in a position Tier 1 codegen cannot handle (comparison
  source, BIF argument, or `Swap` operand) -- the pre-scan deopts the whole
  function in that case (see "Y-register deopt" in `src/compiler.rs`).
- `JitCache` -- two-bucket cache (`compiled` / `interpreter_only`).
- `run_or_interpret(cache, compiler, module, name, arity, args, bif_table) -> Result<Term, InterpError>` --
  compiles on first call; routes to native (with `unsafe-jit`) or
  interpreter; always returns correct results.
- `JitError` -- `UnsupportedOpcode`, `Module(ModuleError)`, `FunctionNotFound`, `FinalizePanicked`.
  `FinalizePanicked` wraps a `catch_unwind` around `finalize_definitions`: a
  cranelift relocation-overflow panic (a PC-rel32 relocation cannot reach the
  host symbol under ASLR) is caught, the affected function degrades to
  interpreter-only, and a `FinalizePanicked` POISONS the `JitCompiler` so
  every subsequent compile on that thread also degrades (cranelift is not
  panic-safe). The proper fix (a custom `JITMemoryProvider` sited within
  PC-rel32 reach of the host shims) is blocked on a cranelift API gap; see
  the `[Perf/JIT]` relocation-overflow entry in `docs/process/backlog.md`.

## Open questions

None. All C1 design questions resolved:
- Reduction counter: `JitFrame::fcalls` field reserved; not actively decremented
  at Tier 1. Will be wired at Tier 2.
- Stack-map granularity: per-basic-block.
- Call opcode support: deferred (interpreter fallback).
- Y-register operands in comparison/BIF positions: deopt-to-interpreter via
  pre-scan. Tier 2 will pre-materialize Y->X before comparison ops.

### JIT Tier 2 trigger -- DECIDED (ADR 0017): DEFER, substrate-first (trigger refined ADR 0018)

The plan.md "JIT Tier 2 trigger condition" open question is settled by
ADR 0017 (Accepted): go/no-go is **DEFER**. Tier 2 (type-specialized
dispatch) + the `dreamvm-types` lattice consumer stay **CONTINGENT** and
are sequenced **after** the substrate program, not in parallel with it.

**Trigger refined by ADR 0018** (after the post-N3 re-measurement + the
A4/A5 dispatch audits): fib's residual is now genuine per-instruction
dispatch (the gating-bookkeeping sub-arc is exhausted), meeting the
*letter* of ADR 0017's trigger -- yet Tier 2 still does NOT arm. The
interpreter-side dispatch levers ADR 0017 implicitly treated as absent
are real and un-pulled: instruction encoding (superinstructions + operand
pre-resolution), IR instruction-count reduction (register allocation /
`Move` elimination), and the dispatch *mechanism* itself -- DREAM
dispatches by a `match` over the 592-variant `Instruction` enum (a
*switch* interpreter), whereas OTP's interpreter (the layer BeamAsm
amplifies) is computed-goto threaded code (`Goto(Rel) = goto *ptr`). A
dispatch-attributable residual now arms Tier 2 only when those
interpreter levers are ALSO exhausted AND the gap is within the ~2x-4x a
template JIT can plausibly close (fib's ~61x is not -- even an optimistic
~4x leaves ~15x). ADR 0018 also reframes the perf bar: fib's pure-
dispatch microbench is gated at best-achievable-by-the-interpreter, not
1.5x.
ADR 0017 carries the full reasoning, the BeamAsm evidence (C BEAM's own
JIT is a ~2x template/copy-patch JIT, far short of DREAM's 17x-1500x gap,
which is a boxed-`Term` representation cost a JIT cannot recover), the
trigger condition, the precise Tier 2 definition, and the perf-bar
framing note. The summary:

- The perf bar is now MEASURED, not hypothetical: 4 of 5 compute
  workloads FAIL 1.5x (`docs/perf/status.md`) --
  fib 125x, sieve 1513x, ring 98x, gen_server 17.5x; factorial passes.
- Three independent analyses (ADR 0013) trace the gap to a **single root
  cause**: `Term` is a 56-byte boxed enum with manual `Clone`/`Drop`, not
  an immediate tagged word. fib's clones are 100% `Int` clones; sieve is
  `Box`-per-cons; 248 kB/proc is the 56-byte slot times every per-process
  term store. This is the **interpreter's** data representation, below the
  JIT.
- The substrate program (narrow-`Term` N0-N5 per ADR 0013, multi-scheduler
  decomposition, dispatch-loop A1-A5) attacks that exact cause. Tier 2 JIT
  is a *different* lever (specializing already-emitted machine code); it
  cannot recover the cost of a boxed `Term` that the interpreter and any
  deopt path still pay. Spending Tier 2 effort before the rep is narrowed
  would optimize on top of the wrong substrate.

So: **land the substrate wins, RE-MEASURE the bar, and trigger Tier 2 only
if the substrate path still misses 1.5x on a workload class.** Verified
against `docs/stewardship/performance-bar.md` (Tier 2 is named there as
"the lever if Tier 1 + LatencyPolicy + multi-scheduler does not meet it" --
i.e. explicitly downstream of the substrate baseline), so deferring Tier 2
is consistent with the bar, not a deviation from it. The `JitFrame::fcalls`
reservation and the Y->X pre-materialization note above remain the Tier 2
design hooks for when (if) it triggers.

## Current state -> Gate-2 (sequenced path, honest)

This section is the pickup map for the next agent. **v0.7 UPDATE: the JIT
IS now the dispatch keystone** -- the conditions ADR 0017/0018 set have
been met. narrow-`Term` shipped (the precondition), and the interpreter
dispatch levers are exhausted: superinstructions were measured + reverted
(regressed fib), switch->threaded measured a regression, move-elim closed
(see `docs/perf/experiments/dispatch-levers.md`). The post-N3 re-measure
(2026-06-30) puts the real-application classes at a coherent 2.9-3.9x
dispatch floor -- dispatch-attributable AND within the ~2-4x a template
JIT can close, so the ADR-0018 trigger closes for a real workload for the
first time. **fib (~45-61x near-pure dispatch) stays the documented floor
-- report-only, never a gate; Tier 2 targets the app classes, not fib.**
The lever seed + the full A/B target is `docs/perf/experiments/jit-tier2.md`.
The readiness-frontier work below is what makes the JIT a viable execution
path the day a chunk lands.

The JIT's readiness frontier -- the work that makes it a *viable*
execution path. **Steps 1, 2, and 6 LANDED 2026-06-30 (`perf/jit-tier2`);
3 and 4 were superseded by what the build learned; 5 (S3) is now THE
keystone.** The detailed per-step ledger + the live A/B verdict live in
`docs/perf/experiments/jit-tier2.md`.

1. **Widen the leaf-function opcode set -- DONE.** The single-operand
   type-test cohort (`IsPid`/`IsList`/`IsNil`/`IsNonemptyList`/`IsTuple`/
   `IsMap`/`IsFloat`/`IsNumber`/`IsBinary`/`IsReference`/`IsPort`/
   `IsFunction`/`IsBitstring`/`IsBoolean`) and the two-operand
   `IsTaggedTuple`/`IsFunction2`/`TestArity`/`SelectTupleArity` all
   lowered, each a shim mirroring the interp guard + an interp-differential
   equivalence test.

   **Native-record READ / type-test opcodes (OTP 29 typed records) -- DONE.**
   `IsAnyNativeRecord` (186), `IsNativeRecord` (187), `GetRecordElements`
   (188), `IsRecordAccessible` (190), `GetRecordField` (191), plus the
   `erlang:is_record/1,2` guard BIFs (which already ride the generic
   `Bif1`/`Bif2` dispatch), now lower so a function that only READS or
   MATCHES native records stays JIT-compiled. Each shim reads the record
   instance through the interpreter's OWN `dreamvm-term` accessors
   (`Term::is_native_record`/`as_native_record`/`NativeRecord::field`) --
   no repr layout is reimplemented -- so JIT == interp is the oracle
   (`tests/equivalence.rs`). The guard ops branch to the fail label
   (or deopt when the label is out-of-region / `NO_FAIL`);
   `GetRecordField` deopts-to-interp on ANY failure (non-record /
   id-mismatch / missing-field), pure up to the single success write so the
   whole-region re-run reproduces the exact `badrecord`/`badfield`/branch
   behaviour -- the same discipline as `GetTupleElement`.
   **`PutRecord` (189, record CONSTRUCTION) -- DONE.** The one allocating
   native-record opcode now lowers via `shim_put_record`: it writes
   `Term::native_record` into the SAME slot-collected arena `PutTuple`
   already bumps (`Term::from_boxed`), so it is GC-safe for the identical
   slot-boundary reason (step 3 below) -- no per-basic-block stack map.
   Construction reuses the interpreter's OWN core (`classify_record_id` /
   `build_created_record` / `build_updated_record`, extracted as pub free
   functions in `dreamvm-interp` and shared by `op_put_record`); no record
   layout is re-implemented in the JIT. The shim constructs when the
   definition resolves from the executing module (`ShimCtx.module`) and the
   build succeeds; it DEOPTS (like `GetRecordField`) on a foreign external
   id (needs the process module table), an unknown / non-exported /
   malformed definition, a non-atom update field, any `badfield`/`novalue`,
   or a non-record UPDATE src -- pure up to the single success write, so the
   whole-region re-run raises the exact `badrecord`/`badfield`/`novalue`.
   Y operands deopt via the pre-scan. **`erlang:is_record/3`** is a `Bif3`, which the Tier-1
   JIT does not lower at all (no `shim_bif3` / codegen arm); it stays on the
   deopt path (in practice the compiler inlines is_record/3 guards to
   primitive tuple tests, so a surviving `Bif3` call is rare).
2. **Data-access opcodes -- DONE.** `GetTupleElement`/`GetHd`/`GetTl`/
   `PutList`/`PutTuple` + the full map-op family
   (`GetMapElements`/`PutMapAssoc`/`PutMapExact`/`HasMapFields`).
3. **GC safepoints -- SUPERSEDED (not needed for leaves).** The S1b build
   proved a JIT'd leaf allocates into the SAME slot-collected arena the
   interpreter uses and returns BEFORE the next slot-boundary GC, so its
   result is a normal root the next slot -- no per-basic-block stack maps.
   DREAM's GC is slot-boundary only, never mid-instruction. Stack maps only
   become relevant for step 5 (non-leaf / suspendable JIT bodies that are
   live across a collection).
4. **Reduction accounting -- EXACT (CFG-aware per-block, #207).** Superseded the
   original "NOT OWED for leaves" framing: once S3 introduced non-leaf / looping /
   suspendable JIT bodies, the JIT owes a real reduction charge. It now charges
   PER BASIC BLOCK on the taken path so JIT reductions == interpreter reductions
   exactly for every acyclic region (leaf / branchy / S3a-inlined / S3d-native /
   S3e-tail / cross-module). The self-tail loop (S3b) yield-backedge and the
   recursion burst driver charge their own (over-charging, never-starve)
   per-iteration `iter_cost`. See the "JIT reduction accounting -- EXACT" section
   above.
5. **Inter-function calls (`Call`/`CallOnly`/`CallExt`/`CallExtOnly`) -- S3,
   THE KEYSTONE. Same-module `Call` (S3a inline / S3d native), same-module
   `CallOnly` (S3e native tail call), cross-module `CallExt`/`CallExtOnly`
   (epoch-guarded native), recursion (self + mutual, non-tail), and tail-call
   cycles (mutual/cyclic TAIL recursion) ALL stay in JIT natively.** The
   structural cliff. The live-path A/B
   (step 6) proved that JIT'ing leaves one-call-at-a-time through the
   re-entrant seam is a NET LOSS (~2.4x slower; per-call re-entry overhead
   is the ceiling). The win requires compiling a hot function AND its leaf
   callees into ONE native body so frame setup is paid once per hot region.
   Needs (a) a JIT->JIT call ABI threading `JitFrame`, (b) a JIT->interp
   trampoline for callees that did not compile, (c) the `call_stack` field
   in `ShimCtx` made live, (d) yield-safe suspension. **Must not be
   attempted as a single pass; it is the multi-session structural core of
   the v0.7 JIT program.**
6. **Scheduler hot-loop integration -- DONE (S7), but NOT the win.** The JIT
   is NO LONGER standalone: `dreamvm-jit-cranelift` registers a
   `LeafJitHook` at VM boot (behind `unsafe-jit`), a per-`{module,function,
   arity}` hotness counter compiles on the Nth call, and `op_call`/
   `op_call_only`/`op_call_ext` route local/tail/cross-module leaf calls
   through it (frame-reuse over the caller's x_regs). BUT the live-path A/B
   verdict (see step 5) means `unsafe-jit` stays OUT of CI -- the ADR-0009
   >=20% gate is not clearable on the live seam until S3 delivers.
7. **Tier 2 (type specialisation + `dreamvm-types`) -- v0.7, gated on S3.**
   `dreamvm-types` still has no live consumer; S4 is its first, and it only
   pays off once S3 amortizes the per-call re-entry (specializing a leaf's
   ALU op does not move the needle while re-entry dominates).

**Honest bottom line for the next agent:** steps 1-2 are real,
self-contained increments that widen the JIT cheaply and are fully
testable via the `tests/equivalence.rs` interp-differential harness
without touching the scheduler. But steps 3-6 (GC safepoints, reduction
accounting, inter-function calls, scheduler integration) are the load-
bearing distance to "the JIT can close Gate-2," and they are large,
sequenced, and gated on the substrate-vs-JIT trigger that currently says
*not yet*. The framing that "the JIT closes Gate-2" is optimistic: even
fully realized, a Tier 1 shim-dispatch JIT pays the boxed-term/shim-call
cost on every operation, and the dispatch-mechanism and X-reg-footprint
levers in the interpreter are both ahead of it in priority and cheaper to
land. Treat JIT work as *readiness investment*, not as the Gate-2
critical path, until ADR 0018's trigger conditions are met and
re-measured.
