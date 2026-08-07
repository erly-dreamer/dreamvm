# Gate-2 capability map: DREAM's JIT surface vs the BeamAsm study

Status: Closed. A point-in-time study for the v0.6-era Gate-2 program.
Its central finding has landed; ADR 0023 dropped the program's bar and
ADR 0024 shipped its outcome. Kept for the corpus evidence in section 2.

Status note (currentness): this is a point-in-time design study dated
2026-07-10. Its central "single missing structure" (section 3.1's
persistent, code-index-versioned per-MFA dispatch slot table) has since
LANDED as the Gate-2 A0 increment, and A1 (general cross-module calls
over that slot) landed with a narrowed safe boundary. See
[gate2-jit-program.md](gate2-jit-program.md) for the current program
state and run records; read section 3.1's "Missing" item as the
pre-A0 gap this study identified, now addressed. The corpus evidence
(section 2) and the capability inventory (section 1) remain the
reference analysis. The design content below is unchanged.

Design study, 2026-07-10 (lane GD, task #71). Reads with
`beamasm-architecture-study.md` (the reference model) and feeds
`gate2-jit-program.md` (the program). This doc inventories what DREAM's JIT can
do TODAY, maps each Gate-2 problem to what exists / is missing / is reusable vs
must be replaced, states where admission tops out against real OTP code, and
corrects the crate doc's now-stale "Current state -> Gate-2" step list with
evidence.

## Bottom line up front

**Gate-2 for real-world OTP code is a COVERAGE problem, not a density problem.**
DREAM's JIT is a sophisticated per-region optimiser (unboxed fixnum lattice,
defunctionalised-CPS recursion, CFG-exact reductions, fair native resume), but
it admits only **~2.4% of recursive functions** in real OTP apps (768 of ~5,783
body-recursive functions after the W1-W3b widening; `admission-corpus-sizing-
2026-07-10.md`, `admission-w3b-2026-07-11.md`). The remaining 97.6% run fully
interpreted because they are cross-module (71.6% of rejections), fun-carrying,
exception-carrying, or Y-register-shaped. That is why mix-compile sits at 7.35x,
dialyzer / erl_scan / erl_parse are slow, and gen_server hops are 8.89x; the
hot code never reaches native execution. **The lever those workloads need is
COVERAGE (convert interpreted cross-module/fun/exception code to native), not
per-op density.** ADR 0023 gates v0.7 on exactly those application classes
(pingpong / fanout / presence / http), not on the fib/saturation microbenches
the density levers move.

The current capability set is DEEP but NARROW. Almost every piece is REUSABLE
(the recursion substrate, the deopt/unwind machinery, the shared-frame ABI, the
fair-resume seam, the epoch guard), but the ADMISSION MODEL (region-inline,
pure-only, co-resident-callee-only, deopt-fallback) is what must be REPLACED to
go universal. The single missing structure is a persistent, code-index-versioned
per-MFA dispatch table (section 3.1), the direct analog of BeamAsm's
`Export.addresses[active_code_ix]`.

The crate doc's step list (steps 1-7) is a COMPLETED historical sequence that
has been overtaken by events; section 4 corrects it.

---

## 1. Current JIT capability inventory

Organised by what it is, not by the order it shipped. All in
`crates/dreamvm-jit-cranelift`.

### 1.1 Execution shapes admitted (native)

- **Leaf cohorts.** The full type-test cohort (`IsPid`/`IsList`/`IsTuple`/
  `IsMap`/... + `IsTaggedTuple`/`TestArity`/`SelectTupleArity`), the data-access
  family (`GetTupleElement`/`GetHd`/`GetTl`/`PutList`/`PutTuple` + the full map
  ops), and native-record READ/TYPE-TEST + `PutRecord` construction. Each shim
  mirrors the interpreter guard exactly; interp-equivalence is the oracle.
- **Region inlining (S3a).** A hot head plus the transitive closure of its
  inlinable local callees compile into ONE native region over a shared frame
  (`S3_INLINE_BUDGET` cap; whole-region rejection on any non-inlinable op). Inline
  BEATS a native call by ~10%; frame setup is paid once per region.
- **Same-module calls.** Non-tail `Call` (inline / native JIT->JIT call S3d),
  tail `CallOnly` (native tail call S3e over the shared frame, acyclic subset).
- **Cross-module `CallExt`/`CallExtOnly`** (P1/P2): native-lowers when the callee
  is co-resident in the caller's per-thread hook cache AND `ext_callable`
  (non-recursive, makes no cross-module call itself, not a self-tail loop,
  module-agnostic). Per-`CallExt`-site epoch guard for hot-swap correctness. Also
  the static `erlang:++/2` BIF form and the W3b never-returning `erlang:error/1`
  / `nif_error/1` call-out.
- **Recursion mode.** Self-tail loops (S3b native loop + reduction-yield
  backedge), general self + mutual non-tail recursion (Shape-1 unwind-to-interp,
  `recursion_scc` + `compile_scc`, burst-clamped), and tail-call cycles (mutual
  cyclic tail recursion as an SCC). Fused two-member hot state keeps raw
  `(N, Acc)` across member labels.
- **Bit-syntax (partial).** `bs_start_match3`/`bs_start_match4` (context resumed
  in place via `match_context_mut_unique`), `bs_match` (aligned field decode
  through the shared `run_bs_match_commands` core), and standalone
  `bs_get_binary2` / `bs_get_tail` (task #70). Native `band`/`bor`/`bxor` in
  `emit_fixnum_arith`.
- **Admission widening W1-W3b.** W1 (Y-register `get_list`/`put_list` cons
  shapes), W3 (Y-register `get_tuple_element`/`put_tuple2`/`swap`), W3b Part 1
  (never-returning error call-out, +415 functions), W3b Part 2 (`is_tuple`/
  `test_arity` Y-src). Accepted body-recursive: 209 -> 389 (W3) -> 768 (W3b).

### 1.2 Optimisation machinery

- **Tier-2 unboxed fixnum lattice.** `UnboxedLattice` carries raw i64
  accumulators through self-tail loops and recursion-mode segments; exact
  small-integer equality/`select_val` headers are lattice-transparent; two
  profile-backed fixnum-store fast paths skip `Term::drop`. Tracks lower bounds
  today; the type-chunk work (#55) adds upper bounds + entry/first-use guard
  elision.
- **CFG-exact reduction accounting (#207).** Per-block charge on the taken path;
  JIT reductions == interpreter reductions for every acyclic region and the
  self-tail loop. `HotBudget` SSA accumulator flushes at region exits for typed
  hot loops.
- **Cold-exit outliner.** Typed fused non-tail exits materialise raw X0/Y0 and
  spill via shared cold blocks (`shim_typed_current_spill` / `shim_raw_tail_
  unwind`), keeping hot typed state in generated code.

### 1.3 Suspension / correctness substrate

- **Deopt / unwind.** Whole-region re-run-from-args for pure regions; Shape-1
  side-table-free unwind (the interp call_stack/y_stack IS the reconstruction
  target; spill innermost-first, reconstruct outermost-first); burst-clamped
  native recursion bounds machine-stack depth. `has_ext_calls` reinterprets with
  the process `module_table` so a cross-module deopt re-resolves the callee.
- **Fair native resume.** Yields at the reduction budget WITHOUT unwinding and
  re-enters the same process directly when it is the best runnable candidate (R2,
  `native-resume-fair-2026-07-10.md`); the FastResumeProbe / world-quiet gate.
- **JIT_STACK_RED_ZONE.** Guards non-fused non-tail self-recursion from bouncing
  `execute_jit <-> call_function` off the machine stack to overflow (release-only
  repro).
- **Epoch guard + code_load_epoch.** Global AtomicU64 bumped after every
  module_table mutation; per-thread hook clears its JitCache on epoch move (P0);
  per-`CallExt`-site guard deopts on concurrent reload (P1); `JitCache::retire`
  graveyard for baked-literal UAF safety.
- **CurrentProcessSlot.** A safe-Rust `c_p` analog in `ProcessBifCtx` (stable
  pid + LocalPidKey, `with_current_process` keyed-borrow primitive, no raw
  `&mut Process` cached across ops). Behaviour-neutral, already backing the
  interpreter's hot send/receive path; built AHEAD of its process-op-JIT and
  wake-classification consumers (`current-process-slot-2026-07-09.md`).

### 1.4 Filter / narrowing shims

The sieve list-filter helper admission, the `select_val` dense small-integer
index, immediate atoms, the Term-native ETF codec: density work that reduces
per-op cost in already-admitted regions; not coverage.

---

## 2. Where admission tops out: the corpus wall

`admission-corpus-sizing-2026-07-10.md` ran the admission predicates statically
over 8 real OTP-29 apps (406 modules, 33,909 functions, 5,783 body-recursive).
The result is a **structural** ceiling, not a tuning gap:

- **Accepted after all widening: 768 body-recursive (+36 pre-widening base) =
  ~2.4% of recursive functions.** The rest interpret.
- **Cross-module (`ext_call`) dominates the rejected set: 71.6% primary blocker,
  85.0% presence, 231 functions sole-blocked by it.** This is the single largest
  wall.
- **Y-register positions: 79.4% presence, 189 sole-blocked** (W3/W3b converted
  the tuple-op slice; the residual is multiply-blocked).
- **Higher-order (`fun_call`): 4.3% primary. Exception-carrying: 8.6% primary.
  Bit-syntax: 1.3% primary (71 functions).**
- **The SCC-size cap gates NOTHING on its own** (`RECURSION_SCC_MAX=8` is present
  on 48% of rejections but sole-blocker on 0); raising it is not a lever.

The top-20 hottest still-rejected functions are the compiler / parser pipeline:
`erl_eval:expr/6`, `beam_ssa_codegen:cg_block/3`, `v3_core:expr/2`,
`erl_pp:lexpr/3`, `erl_parse:yeccpars2_*`, `cerl_trees:mapfold/4`; every one
carrying a BROAD multi-blocker set (ext_call + yreg + callout + exception +
trim + bit_syntax). The doc's conclusion, verbatim in sense: recursion mode
reaches "the small, pure, list/tuple-shaped arithmetic/collection recursions;
not the compiler pipeline," and that is a structural result. **No single-class
widening breaks the top-20; they need cross-module + funs + exceptions
together.** That is the coverage program.

The gen_server profile (`genserver-machinery-2026-07-11.md`) is the same story
from the runtime side: `gen_server:call` is cross-module OTP code that never
JIT-admits, so its 8.89x is ~18.7% interpreter dispatch + ~18.3% term
clone/drop + a long tail of OTP-necessary monitor/alias/timer lifecycle. The
lane's honest finding: "there is no actionable non-term-model lever >=2% on this
row"; the row is term-model + dispatch bound, and the dispatch half only moves
if the code runs native.

---

## 3. Per-Gate-2-problem capability map

For each problem the study raised: what EXISTS in DREAM, what is MISSING, and
whether the existing piece is REUSABLE or must be REPLACED.

### 3.1 Cross-module calls (the 71.6% wall)

- **Exists:** epoch-guarded native `CallExt` for a co-resident `ext_callable`
  pure-leaf callee; deopt-reinterpret via `module_table`; retire/graveyard UAF
  guard; the hot-swap reload test.
- **Missing:** a persistent, code-index-versioned, per-MFA **dispatch slot
  table** (BeamAsm's `Export.addresses[active_code_ix]`). Today resolution is a
  baked `FuncId` requiring co-residence + a per-site epoch guard; there is no
  slot a caller can resolve at call time, no JIT->interpreter trampoline for a
  not-yet-compiled target, and the `ext_callable` restriction bars any callee
  that is itself recursive or makes a further cross-module call (i.e. most real
  callees).
- **Reusable:** the epoch substrate (as the code-index generation source), the
  deopt-reinterpret path, the retire graveyard, the shared-frame ABI.
- **Replace:** the `ExtView` co-residence snapshot + baked-`FuncId` + per-site
  guard scheme -> a stable dispatch slot the caller reads (a reload rewrites the
  slot; no per-site guard needed). This is the program's FOUNDATION increment.

### 3.2 Funs / apply (4.3%)

- **Exists:** `MakeFun` closure construction; free-var handling.
- **Missing:** any lowering of a fun CALL or `apply`. Both reject.
- **Reusable:** the closure term, `MakeFun`'s free-var spill.
- **Replace:** nothing; this is additive ON TOP of the dispatch table (resolve
  the closure's target through the same slot). Sequenced after 3.1.

### 3.3 Exceptions / try-catch (8.6%)

- **Exists:** deopt-on-raise (the interpreter owns exception shape / stacktrace /
  catch); W3b's never-returning error call-out lowers `erlang:error/1` to an
  unconditional deopt jump.
- **Missing:** admission of a body that CONTAINS a `try`/`catch` or a raise on a
  path; currently the whole region rejects.
- **Reusable:** the deopt/unwind machinery, the pure-up-to-deopt discipline.
- **Replace:** nothing structural; the increment is to **split the catch
  handler / raise site to a cold deopt block** so the hot body runs native and
  only the exceptional path deopts. A native `handle_error` analog (BeamAsm's
  model) does NOT transfer (no Erlang stack of tagged CPs, section 6 of the
  study) and is not needed unless a HOT try/catch body ever profiles.

### 3.4 Bit-syntax / match-context (1.3%, and a density lever)

- **Exists:** `bs_start_match3/4`, `bs_match`, standalone `bs_get_binary2`/
  `bs_get_tail`, native bitwise ops. binary_parse 37.6x -> 18.6x.
- **Missing:** the **unboxed match-context lattice**; the per-field
  `shim_bs_match` C-ABI call is the residual 18x; OTP inlines the field decode
  with native loads. The blocker is that the context bytes live behind an
  `Arc<[u8]>` whose pointer needs an unstable `ArcInner`-offset deref, so the
  byte pointer must come from a safe Rust call today (`jit-bs-decode-inline-
  2026-07-11.md`).
- **Reusable:** the fixnum `UnboxedLattice` pattern (the match-context lattice is
  its structural twin: borrow `(base_ptr, bit_len)` once at the S3b loop header,
  thread `bit_pos` as a loop-carried SSA value, decode natively, re-box at
  yield/deopt/exit).
- **Replace:** nothing; deferred as feature-sized (yield/deopt materialisation
  + GC-safepoint delicacy), the SAME shape as the fixnum lattice. This is task
  #69 and the program's Density-track head.

### 3.5 Process ops (receive / send / monitor: the message rows)

- **Exists:** CurrentProcessSlot (the native `c_p` analog, built and neutral);
  fair native resume; the interpreter process-op path routed through the slot.
- **Missing:** a native process-op region that shares one wakeup/timer/
  signal-drain/save-pointer state across `Send`/`LoopRec`/`RemoveMessage`/`Wait`/
  `WaitTimeout`; the first attempt (C-ABI process shims) made ring +36% cycles
  and was gated OFF (`jit-process-receive-loop-gated-2026-07-08.md`).
- **Reusable:** CurrentProcessSlot as the native slot state the failed attempt
  lacked; the fair-resume seam; the switch-to-receiver design (R2b).
- **Replace:** the C-ABI-process-shim approach -> native slot-state threading.
- **Ownership note:** this problem is the sibling lane's (process-row end-state
  design, task #72). The program doc references it as Track C and sequences it
  independently; it is NOT duplicated here.

### 3.6 GC at native code

- **Exists:** slot-boundary-only young-gen GC; a JIT'd region allocates into the
  slot-collected arena and returns/yields before the next boundary; materialise
  at yield/return.
- **Missing:** nothing for the region model. For the module-level end-goal, a
  guarantee that a long native body yields before exhausting the arena (a
  heap-limit-check-and-yield, BeamAsm's fused limit check but yielding not
  collecting).
- **Reusable:** everything; this is DREAM's structural advantage over BeamAsm
  (no stack maps, no per-alloc Live machinery; study section 2).
- **Replace:** nothing. Do NOT add stack maps.

### 3.7 Reductions / time-slice

- **Exists:** CFG-exact per-block charge; burst clamp; `HotBudget` SSA; fair
  resume. More precise than BeamAsm.
- **Missing:** nothing structural.
- **Reusable / Replace:** keep as-is. The register-resident-counter-for-generic-
  bodies idea is in the graveyard (shims mutate `frame.fcalls` in memory anyway).

### 3.8 Frames / stack / dispatch table

- **Exists:** shared-frame S3 ABI; process-owned continuation stack (the Erlang-
  stack analog); JitCache `(m,f,a) -> FuncId`.
- **Missing:** the persistent per-MFA dispatch slot table (3.1); a cheaper
  inter-fragment call (the native-stack fork, DEFERRED).
- **Reusable:** the continuation stack (yield-safe, GC-walkable), the shared
  frame.
- **Replace:** the `(m,f,a) -> FuncId` per-thread cache is not process-visible or
  versioned -> grow the code-index-versioned dispatch slot table. Do NOT adopt
  the native stack (study section 4).

---

## 4. Correction: the crate doc's "Current state -> Gate-2" step list is stale

`docs/crates/dreamvm-jit-cranelift.md` carries a "Current state -> Gate-2"
seven-step list (widen leaf opcodes / data-access / GC safepoints / reduction
accounting / inter-function calls / scheduler hot-loop / Tier-2) and an "honest
bottom line" that "treat JIT work as readiness investment, not the Gate-2
critical path, until ADR 0018's trigger conditions are met." **Both are overtaken
by events and should not be inherited uncritically.** Evidence:

- **Steps 1-2 (opcode widening): DONE**; the full type-test + data-access +
  native-record cohorts lowered.
- **Step 3 (GC safepoints): SUPERSEDED / NOT NEEDED**; slot-boundary GC means
  no mid-region collection; the study (section 2) confirms even BeamAsm's own
  discipline is materialisation, and DREAM materialises at yield/return only. Do
  not build stack maps.
- **Step 4 (reduction accounting): DONE and EXACT**; CFG-aware per-block (#207),
  more precise than BeamAsm's ~1-per-call.
- **Step 5 (inter-function calls, "the keystone... must not be attempted as a
  single pass"): DONE**; S3a inline, S3d/S3e native call/tail, cross-module
  `CallExt` (P1/P2), self + mutual + tail-cycle recursion ALL native. The
  keystone described here has landed.
- **Step 6 (scheduler hot-loop): DONE (S7)** plus the fair-resume seam beyond it.
- **Step 7 (Tier-2, "gated on S3"): UNBLOCKED and IN FLIGHT**; the type-chunk
  plumbing (#55) is Tier-2's first live consumer; the fixnum lattice already
  ships.
- **The "readiness investment, not critical path" framing is REVERSED by ADR
  0024 and ADR 0023.** ADR 0024 flipped `unsafe-jit` DEFAULT-ON on measured
  multiples (leaf-parallel 1.64x, self-tail loops 6x, non-tail self-recursion
  2.56x); ADR 0023 names the JIT the primary v0.7 ceiling-raiser gated on the
  application classes. The JIT is now the shipped default execution path and a
  first-class Gate-2 lever, not opportunistic readiness work.

**What the step list should say instead** (carried into the program doc): the
inter-function / reduction / GC / scheduler steps are LANDED; the remaining
Gate-2 distance is the **coverage wall**: universal cross-module calls (a
dispatch-table ABI), funs/apply, native-body exceptions, the match-context and
Tier-2 unboxing lattices, and the process-op native slot, each closing a named
slice of the corpus rejection set (section 2). The crate doc's step list is a
completed history; `gate2-jit-program.md` is the live map. When the program's
foundation increment lands, replace the crate-doc section with a pointer to the
program doc rather than re-editing the stale seven steps in place.
