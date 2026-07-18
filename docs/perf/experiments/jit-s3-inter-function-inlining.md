# JIT S3 -- inter-function inlining (the dispatch-win keystone)

> **SUPERSEDED (2026-07-18) -- the "net loss / K=1 slower / S3a is a NULL /
> ~1.1us seam" verdicts in this document were a BENCHMARK HARNESS CONFOUND, not a
> real JIT property.** The s3a/s3d/s3dab/live_jit benches drove the JIT through
> per-iteration `call_function`, which deep-cloned the module every call (a
> ~40us floor, present at the 2026-07-01 measurement) and, after the per-VM
> code-load-epoch change (`5a4dcad04`, 2026-07-13), minted a fresh
> `CodeLoadEpoch` `Arc` per call so the thread-local leaf-JIT cache saw a stale
> epoch and Cranelift RECOMPILED the leaf every iteration -- so the JIT leg
> measured compile/setup cost, not execution. With the shared-`Arc` +
> stable-epoch harness fix (`benches/live_jit.rs` and the other three seam
> benches), the JIT is a NET WIN (~flat, ~2-22x faster than the interpreter
> across these shapes on a single host; a formal quiet-host re-baseline is owed
> before quoting figures). Every net-loss verdict below is reversed; the per-call
> re-entry reasoning is retained for the record, only the top-line results are
> wrong. See `benches/live_jit.rs`'s superseded-verdict note for the mechanism.

- **Lever**: compile a hot function AND its callees into ONE native region,
  entered from the interpreter seam ONCE per region call, so the per-call
  re-entry cost that made the Tier-1 leaf-via-seam a NET LOSS (~2.4x slower,
  ~1.5us/call irreducible; see [[jit-tier2]]) is paid once per hot region
  instead of once per leaf call. This is what turns the correct-but-slow
  Tier-1 foundation into an actual live win. Builds directly on the S0-S7
  surface: same shim ABI, same `JitFrame`, same deopt model -- extended, not
  replaced.
- **Branch**: `perf/jit-tier2` (S3a-S3e sub-chunks stack off it; nothing merges
  to main until a live A/B clears ADR-0009's >=20% on a realistic workload).
- **Status**: **S3a + per-entry scratch reuse + S3d native-call ALL LANDED
  (behind `unsafe-jit`, compilation always-on)**; S3b/S3c/S3e remain DESIGN.
  Sequenced after the [[jit-tier2]] live A/B verdict promoted S3 from "remaining"
  to "the thing that delivers." Arc: S3a alone was a NULL vs ADR-0009's 20% bar;
  per-entry scratch reuse (killing the per-call `y_stack`/`call_stack` alloc)
  FLIPPED it (clears >=20% at realistic K); then S3d native JIT->JIT calls landed
  and measured a RUNTIME NULL -- inline (budget-bump) beats native ~10% at every
  realistic head size, and the budget-bump A/B revealed the real story: **the JIT
  is a 1.6-3.7x win over interp at realistic head sizes** (the tiny-head microbenches
  had been masked by a ~40 us `call_function` process-setup floor). **Shipped win:
  S3a + scratch reuse + a raised `S3_INLINE_BUDGET` for repeated heads.** S3d is
  KEPT as the over-budget/recursion fallback (not a dispatch win); the next real
  lever is **Tier-2** (unbox `Term` / specialize / eliminate shim calls -- the
  shims are the wall, not dispatch). See "S3a landing + measured result",
  "Per-entry scratch reuse", "S3d landing + measured NULL", and "S3d vs the
  budget-bump stopgap, swept by HEAD SIZE" at the end.
- **Depends on / consumes**: [[jit-tier2]] (S0-S7 leaf surface + the live-path
  verdict), [[dispatch-levers]] (why the interpreter side is exhausted),
  ADR 0009 (unsafe feature-gate + >=20% criterion), ADR 0017/0018 (the trigger
  arithmetic). Precedes S4-S6 Tier-2 specialization (still gated on S3
  amortizing re-entry first).

## The load-bearing idea

BEAM's calling convention is already a **shared, caller-saved X-register
file**: a callee reads its args from `X0..X_{arity-1}`, returns its result in
`X0`, and is free to clobber every X-register (the caller spilled anything live
to Y before the `call`). DREAM's Tier-1 codegen keeps every `Term` in the
`JitFrame` register banks (X in `frame.x_regs`, Y in `frame.y_regs`) and only
threads *indices/pointers* through Cranelift SSA values -- `Term` is fat and
never rides a Cranelift register (`dreamvm-jit-cranelift.md:42-44`,
`compiler.rs:461-481`).

Together these two facts make **inlining register-transparent**: splicing a
callee's instruction stream into the caller's Cranelift function needs NO
register renaming and NO argument-marshalling ABI. The callee's ops already
read `X0..` and write `X0`; they operate on the same `frame.x_regs` bank the
caller uses. The only structural edit is the callee's `Return`: instead of
`return_(JITFRAME_OK)` (`compiler.rs:626-632`) it becomes a `jump` to the
caller's post-call continuation block. That is the whole trick. Everything else
below is about bounding it and keeping deopt/GC/yield sound.

This is why the recommendation is **true inlining first** (Model A), not a
BeamAsm-style separate-compilation-plus-native-call ABI (Model B). BeamAsm does
NOT inline -- it compiles each function independently and emits a native
call/return between compiled bodies (verify against `~/github/erlang/otp/`
`erts/emulator/beam/jit/` before citing as fact). Model B is the right
generalization for recursion and code-size-prohibitive callees (S3d), but it is
strictly more machinery than S3a needs, because DREAM's shared-X-file model
makes inlining nearly free where BeamAsm's per-function ABI does not.

## The 8 design questions

### 1. Region selection -- what is an inlinable hot region

A region is a **hot head function C** plus the transitive closure of its
**inlined callees**, discovered at the hotness trip.

- **Trip point**: the existing per-`{module,function,arity}` hotness counter
  (`CraneliftLeafJit::call_counts`, `JIT_HOTNESS_THRESHOLD = 8`,
  `compiler.rs:2322-2329`). Today it only fires for leaves reached through
  `op_call`; S3 lets it fire for a call-bearing head C too. C is compiled the
  first time it goes hot; the region is discovered during that one compile.
- **Discovery**: walk C's instruction slice
  (`function_instruction_range`, `compiler.rs:332-360`). For each
  `Instruction::Call { arity, label }` (`compiler.rs:2197`), resolve the label
  to a local `FunctionIr` via a per-module `label -> (FunctionIr)` reverse map
  (the seam already needs the `label -> (func, arity)` half for
  `try_jit_local_leaf`, `compiler.rs:11755` via `function_at_ip`; precompute the
  full map once per module). If the callee passes the inline predicate, splice
  its slice recursively; otherwise the region does not form (S3a) -- C stays
  interpreter-only, exactly as today.
- **Inline predicate (S3a)**: (a) the callee compiles under the EXISTING
  pre-scan as a JIT-able leaf (no `Call`/unsupported ops -- reuse
  `unsupported_name`, `compiler.rs:1936`); (b) it is not already on the inline
  stack (cycle guard -- refuse to inline a `(module,func,arity)` that is an
  ancestor, so self-recursion and mutual recursion never inline); (c) the
  running total inlined IR-instruction count is under a budget
  (`S3_INLINE_BUDGET`, start ~256 instrs) to bound code size and Cranelift
  compile time.
- **Local vs `call_ext`**: `op_call` (local label, callee in `cur_module`) is
  the S3a target -- the callee IR is one `function_instruction_range` away, no
  loading, no export gate. `op_call_ext` (`ExtFunc` MFA, cross-module,
  `compiler.rs:2199`) additionally needs the target module `Arc` resolved from
  the module table plus the `resolve_exported_function` export gate that
  `try_jit_ext_leaf` already applies (`lib.rs:11712`); defer cross-module
  inlining to S3d.

### 2. The JIT->JIT call ABI -- inline, do not call

**Recommendation: true inlining (Model A) for S3a-S3c; a native JIT->JIT call
ABI (Model B) only at S3d for recursion / oversized callees.**

Inlining means the callee's blocks are emitted INTO the caller's Cranelift
function; there is no call and no ABI. It wins because (see "load-bearing idea")
BEAM's shared caller-saved X-file makes it register-transparent: no arg
marshalling, no register save/restore, callee ops target the same
`frame.x_regs`. The `frame.x_regs` bank is the one already grown to
`X_REG_COUNT` by `grow_x_regs_for_jit` (`lib.rs:11726`) and reused across the
whole region -- so "frame setup paid once per region" falls out automatically:
the seam enters `execute_jit` once for C, and every inlined callee runs inside
that single `JitFrame`.

Model B (compile each function separately, emit a native `call` from C's body
to the callee's native entry, threading `frame_ptr`) is the correct escape
hatch when inlining is illegal or too expensive: a recursive callee (unbounded
inline depth) or a large callee inlined at many sites (code-size blowup). Model
B keeps functions separate (bounded code) and lets the native machine stack
carry recursion, at the cost of a native call/return per call -- which is ~ns,
not the ~1.5us seam re-entry, so it still captures nearly all of the win. S3d
adds it for the recursion case; S3a-S3c do not need it.

### 3. The JIT->interp trampoline -- avoided in S3a, the deep item at S3c

A region will eventually call a non-JIT-able callee (a side-effecting BIF via
`Call`/`CallExt`, a non-leaf, an unsupported op). Two stances:

- **S3a-S3b (no trampoline)**: only form a region when every callee inlines.
  Any non-inlinable `Call` in C leaves the existing pre-scan rejection in place
  -- C simply does not compile, precisely today's behaviour. This is the
  minimal increment and needs none of the reification machinery below.
- **S3c (trampoline)**: to call the interpreter mid-region and RESUME native
  execution, the boundary must reify the interpreter's execution state OUT
  (X regs -- already in `frame.x_regs`; Y regs -- must be in the process Y-stack,
  see Q5; the resume `ip`; the reduction count) AND marshal the callee result
  back into `X0`. This is a `JITFRAME_TRAMPOLINE` status carrying a resume-IP +
  a target MFA/args descriptor; the seam runs the callee via the interpreter
  (`call_function`, `lib.rs:21019`, or an in-loop dispatch for a non-leaf with a
  real `&mut Process`), writes `X0`, and re-enters the region.

**Is it the same machinery as deopt?** Related, strictly harder. Deopt is
one-way (leave native, reconstruct interp state, do NOT return to native).
The trampoline is two-way (leave, run one callee, come BACK to native at the
next op). It reuses the same state-reification side-table as S3c deopt (Q6) for
the "leave" direction and adds a re-entry point for the "return" direction --
which is the OSR-flavoured part. Because re-entering native code mid-body is
what OSR entry points cost, the pragmatic S3c design is: the trampoline does
NOT resume native -- it deopts the remainder of the region to the interpreter
after the callee returns. That collapses the trampoline into "deopt at a call
safepoint, having reconstructed interp state," reusing Q6 wholesale and dodging
OSR. True resume-native trampolining is a later optimization only if profiling
shows a hot region repeatedly trampolines.

### 4. Yield-safety and S2 reduction accounting -- comes due with the first back-edge

S3a is **loop-free by construction** (no self/mutual recursion inlined; the head
C's own `Jump`/back-edges are still pre-scan-unsupported, `compiler.rs:2222`),
so it terminates in bounded steps and the caller's interpreter reduction charge
keeps the scheduler fair -- S2 is STILL not owed, exactly as for Tier-1 leaves
([[jit-tier2]] "no S2 needed"). This is the same argument that holds today; S3a
does not weaken it.

S2 comes due at **S3b**, the first increment that admits a back-edge (either
inlining a callee that contains a loop, or S3d converting a self-recursive head
to a native tail-loop). Then:

- **Where the check goes**: decrement `frame.fcalls` (the field exists,
  initialized to 4000, currently never decremented -- `frame.rs:49-50`,
  `compiler.rs:2470`, `dreamvm-jit-cranelift.md:110-155`) at each **back-edge
  only** (loop headers), and branch to a yield block when it reaches 0. Not
  per-op (that was measured to cost more than it saves at Tier 1,
  `dreamvm-jit-cranelift.md:67-73`) -- only back-edges can starve the scheduler.
- **How a mid-region yield suspends and resumes**: a yield is a
  **deopt-at-a-safepoint-plus-reschedule**. At the loop-header safepoint,
  reconstruct interp state (Q6): live X already in `frame.x_regs`, live Y in the
  process Y-stack (Q5), set `process.ip` to the loop-header IP, return a new
  `JITFRAME_YIELD` status. The seam sets `process.ip` and returns the
  scheduler's yield step; on resume the INTERPRETER runs from that IP (it may
  re-trip hotness and re-JIT later). The region is NOT re-entered natively
  mid-body -- no OSR. Yields fire every ~4000 reductions, so ceding native speed
  for the interpreter to carry one loop across the yield boundary is negligible,
  and it buys us out of the entire OSR-entry-point problem.

### 5. GC safety across the region -- keep every live Term in a process-owned bank at safepoints

Tier-1's premise ("a leaf runs to completion in one slot, no mid-instruction
GC, results are roots at the next slot boundary" -- `compiler.rs:2437-2452`,
[[jit-tier2]] S1b) holds unchanged for **S3a**: a pure loop-free region still
runs to completion within one slot, allocates into the thread-local
`current_arena` (`dreamvm-term/src/arena.rs:125`, the currently-scheduled
process's arena -- no process pointer needed in the frame), and returns before
the next slot-boundary GC with its result in `X0` as a normal root. So **S3a
needs no stack maps** and no GC-visibility work -- it is "a bigger leaf."

The premise BREAKS at S3b/S3c, where a yield or trampoline is a point at which
GC CAN run mid-region while native frames hold live Terms. The rootset at those
points is the process's X bank + Y-stack. **The containment strategy is to make
those the SAME banks DREAM's GC already roots**, not to emit Cranelift stack
maps:

- X is already handled: frame-reuse made `frame.x_regs` the process's own
  register bank (`lib.rs:11716-11719`, `execute_jit` runs over the caller's
  `x_regs`), which the GC already roots.
- Y is NOT yet: `execute_jit` allocates a region-local `y_stack: Vec<Term>`
  (`compiler.rs:2454`) invisible to the GC. **S3b must extend frame-reuse to Y**
  -- point `frame.y_regs` at the process's real Y-stack, mirroring the X fix --
  so at any safepoint the live Y slots are GC-visible and a resumed interp run
  finds them.

With both banks process-owned, the rootset at every safepoint is
`x_regs[0..live] + y_regs[0..y_len]`, already GC-rooted, **zero new stack maps**.
The one invariant to hold: safepoints occur ONLY at BEAM-instruction boundaries
(loop headers, pre-trampoline-call) where all live BEAM registers are flushed to
the banks -- never mid-shim (shims run to completion) and never with a live
owned `Term` stranded in a Cranelift SSA value. The Tier-1 model already
satisfies the last part: SSA values carry only indices/pointers, never owned
`Term`s, so there is nothing to spill. This is the highest-blast-radius surface
(a missed root is a UAF); the mitigation is structural (banks are the GC's
existing roots; safepoints are instruction-aligned), not a fragile stack-map
table. S3b's validation MUST include a GC-stress run (a region that allocates
across a forced slot-boundary collection).

### 6. Deopt reconstruction with side effects -- re-run-from-args for S3a, resume-at-IP for S3c

Tier-1 deopt re-runs the whole leaf in the interpreter from the ORIGINAL args.
Live calls restore the process X registers and return `NotCompiled` to the
current dispatcher; the standalone runner uses `call_function`. This is sound
because a leaf is side-effect-free.

- **S3a keeps re-run-from-args UNCHANGED** by restricting the region head C to be
  **itself pure** (its only impure ops are allocations -- which just make
  slot-collected garbage on a re-run -- and calls to pure inlined leaves). A
  guard failure anywhere in a pure region re-runs the whole region from C's
  saved args, exactly like a leaf. No deopt side-table. `saved_args`
  (`compiler.rs:2452`) already exists. This is the crucial simplification that
  makes S3a small.
- **S3c (side-effecting region) needs resume-at-IP**, because a region that has
  already sent a message / mutated the dictionary CANNOT re-run from the top. It
  replaces "re-run from args" with a **deopt side-table**: a map from each
  native deopt/guard point to `(BEAM resume ip, reconstructed call_stack deltas,
  y_len)`. On a mid-region guard failure the seam reads the entry, materializes
  the interpreter `call_stack` (including a synthetic `ReturnFrame`,
  `lib.rs:11816`, for each inlined call site still "open" at the failure IP so a
  failure inside an inlined callee L resumes inside L with C's return frame
  present), sets `process.ip`, and resumes the interpreter FORWARD from there.
  This side-table is S3's genuinely novel correctness artifact (BeamAsm avoids it
  by not inlining). It is also exactly what the S3c trampoline (Q3) and the S3b
  yield (Q4) reuse -- one reconstruction mechanism, three callers.

### 7. Incrementality -- the smallest live-net-win increment and the sequence

**S3a is a real win** and needs almost none of the scary machinery: pure
loop-free head C with pure JIT-able leaves inlined, whole-region deopt
re-run-from-args, no trampoline (region-deopt on any non-inlinable callee), no
S2 (loop-free), no new GC work (runs to completion in-slot like a big leaf). It
converts "interpret C + one seam entry per leaf call" into "one seam entry for
C's whole native region," which is precisely the re-entry cost the live A/B
identified as the ceiling.

**Honest success condition for S3a**: the win scales with K = the number of leaf
calls folded into one region entry. At K=1 it degenerates to Tier-1 (the ~1x
`add` case, [[jit-tier2]] S7(d)); it should clear ADR-0009's >=20% for a head
that calls several leaves per invocation (K>=~3-4). The S3a criterion bench must
be a hot head calling K leaf helpers, measured region-vs-interp, with K swept --
NOT a single leaf. If S3a does not clear 20% at realistic K, that is the signal
that the win needs S3d (folding C's own caller in too, so C is a native call not
a seam entry), and that finding is itself the deliverable.

Sub-chunks:

- **S3a (L) -- pure inlining, no loops, no trampoline.** Factor the
  per-instruction loop of `compile_one` (`compiler.rs:601`) into a re-entrant
  `emit_instrs(builder, state, slice, inline_ctx)`; per-inline-instance label
  namespace; callee `Return` -> jump to continuation; the inline predicate +
  cycle guard + budget (Q1). Reuse the pre-scan, shim ABI, `JitFrame`, deopt
  re-run-from-args, cache/hotness. Validation: `tests/equivalence.rs`
  interp-vs-JIT differential on a head + inlined leaves (guard-fail, alloc,
  nested inline); a K-swept criterion A/B. Ships behind `unsafe-jit`.

  **The exact S3a change points (verified against `compiler.rs`, 2026-07-01):**
  1. **Pre-scan (`compiler.rs:496-500`)** rejects any `unsupported_name` up-front,
     and `Call` is unsupported (`:2197`). S3a must NOT reject a `Call` whose target
     resolves to an inlinable leaf -- change the pre-scan to walk the region
     (head + would-be-inlined callees) and reject only if a NON-inlinable op
     remains after inlining. Keep whole-region rejection (C stays interpreter-only)
     when any callee fails the predicate -- no partial regions in S3a.
  2. **Label blocks (`compiler.rs:396` `label_blocks: HashMap<u32, Block>`,
     populated `:570-577`, read `:606-607`)** are keyed by the RAW label `n`.
     Inlining a callee (or the same callee twice) collides. Namespace it:
     key by `(inline_instance_id, label_n)` -- a per-splice id bumped for each
     inlined callee -- so the head and each inlined body get disjoint blocks. The
     block pre-pass (`:570-577`) and the `Label`/branch lookups (`:606`, `:1475`,
     `:1527`, `:1910`) all thread the current instance id.
  3. **`Instruction::Return` (`compiler.rs:626-631`)** emits `return_(JITFRAME_OK)`.
     For an INLINED callee it must instead `jump` to the caller's post-call
     continuation block (the `Call`'s fallthrough). Only the OUTERMOST (head)
     `Return` keeps `return_`. So `emit_instrs` carries an
     `Option<continuation_block>`: `Some` for an inlined body (jump there on
     `Return`), `None` for the head (real return). `FuncInfo` (`:616-624`) stays
     `return_(JITFRAME_DEOPT)` in both (a no-clause-matched deopt is region-wide).
  4. **The instruction loop (`compiler.rs:601`)** becomes `emit_instrs(builder,
     state, slice, cont, inst_id)`. At a `Call { arity, label }` to an inlinable
     local leaf: resolve the callee `FunctionIr` via a per-module
     `label -> FunctionIr` reverse map (the seam already needs half of this for
     `try_jit_local_leaf`; `function_instruction_range` `:332` gives the slice),
     create a fresh continuation block, recurse `emit_instrs(callee_slice,
     Some(cont), new_inst_id)`, then `switch_to_block(cont)` and continue the head.
     The cycle guard (refuse an ancestor `(m,f,a)`) + the `S3_INLINE_BUDGET`
     instr-count cap bound it.
  Everything else (shim declaration `:502-548`, frame setup, deopt dispatch,
  `saved_args` re-run) is unchanged -- S3a is "a bigger `compile_one`."
- **S3b (L) -- back-edges + S2 + GC-visible Y.** Admit a loop (inlined looping
  callee); `frame.fcalls` decrement + check at back-edges; `JITFRAME_YIELD` =
  deopt-at-safepoint-plus-reschedule; extend frame-reuse to the process Y-stack
  (Q5). Validation: a yielding region under multi-scheduler load + a GC-stress
  run across a forced collection; differential vs interp.
- **S3c (XL) -- the deopt side-table + interp trampoline.** Resume-at-IP
  reconstruction (Q6) with synthetic inlined `ReturnFrame`s; region admits a
  side-effecting non-inlinable callee via the trampoline (Q3, collapsed to
  deopt-after-callee). This is the multi-session structural core; do not attempt
  before S3a/S3b land and measure.
- **S3d (M) -- Model B native JIT->JIT call + recursion.** A native call ABI
  threading `frame_ptr` for recursive / oversized callees; optional self-tail
  -> native loop for a recursive head. Re-sequenced to NEXT after the S3a scratch
  reuse (the residual per-entry cost is structural seam re-entry -- S3d amortises
  it by making the head a native call, not a per-call seam entry, which also
  rescues the K=1/low-K regime). **Spike GO (2026-07-01):** the core mechanism is
  proven feasible -- a later-compiled `caller` natively calls an
  earlier-finalized `callee` by its stable `FuncId` (`declare_func_in_func`)
  across two `finalize_definitions` batches, threading the
  `(frame_ptr, ctx_ptr) -> status` shim ABI and returning the callee's status
  (test `s3d_spike::jitmodule_cross_batch_native_call_returns_callee_status`).
  No Cranelift blocker, so NO raw-pointer `call_indirect` fallback is needed.
  **S3d EMISSION LANDED (2026-07-01, `59c7796b` foundation, `c1385868` emission,
  `a1701091`/`b5873f55` benches) -- measured a RUNTIME NULL.** See "S3d landing
  + measured NULL" and "S3d vs the budget-bump stopgap, swept by HEAD SIZE" at
  the end of this doc for the full result. Headline: native-call is ~10% SLOWER
  than the budget-bump inline at every realistic head size (up to M=256); the
  seam cost S3d targeted was already banked by the scratch reuse; the residual is
  Tier-1 shim execution (Tier-2 territory), not dispatch. What landed and is
  green (47 equivalence tests under `unsafe-jit`): (1) `FuncId` in
  `CompiledFunction` + a recursive compile-graph in `compile_function` (callee
  compiled first into the shared `JITModule`, head OWNS the callee
  `CompiledFunction`s -- structural keep-alive, not cache-eviction-hope);
  (2) `plan_native_targets` (v1 policy: native-call a callee called >=2x that is
  native-callable) -- SINGLE SOURCE OF TRUTH, one plan consumed identically by
  the pre-scan (`region_inlinable`'s `native` set), the emitter
  (`emit_instrs`'s `native_map`), and the compile-graph; the transitive-purity
  gate (`native_callable`) rejects an impure callee anywhere in the tree
  (`region_gate_rejects_a_transitively_impure_callee`); (3) native-call emission
  (`declare_func_in_func` + `call` threading `frame_ptr`/`ctx_ptr`; nonzero
  status propagated up; `execute_jit` re-runs the OUTERMOST on any non-OK for the
  interp-identical result + faithful multi-frame stacktrace) -- no S3c
  side-table, no live `call_stack`; (4) the deopt-inside-native-callee
  differential + the K-swept bench + the budget-bump A/B. **Policy correction
  the data forces:** the v1 ">=2x -> native" preference is runtime-suboptimal
  (inline wins whenever it fits); native-call should be the FALLBACK for
  un-inlinable callees only (over-budget code-size valve, or recursive). S3d is
  KEPT as that fallback, not chased as a dispatch win. Recursion (self-tail ->
  native loop, fib) still needs S3b reduction accounting and stays deferred; the
  ABI is wired so recursion is a later add. fib stays report-only, never a gate.
  Two bench-only env knobs (`DREAM_JIT_FORCE_INLINE`, `DREAM_JIT_BUDGET`, cached
  `OnceLock`) drive the A/B; default behaviour unchanged.
- **S3e (S) -- cross-module (`call_ext`) inlining.** Extend Q1 discovery across
  the module table with the `resolve_exported_function` export gate.

### 8. Tier-1 reuse vs change

**Reused verbatim**: the whole shim ABI (`shims.rs`) -- inlined ops emit the
same shim calls; the then-current shim context; the `JitFrame` X/Y layout for S3a; `execute_jit`'s
frame setup + deopt dispatch (`compiler.rs:2429-2501`); the pre-scan predicates
(`unsupported_name`, `is_y_reg`) for validating inline candidates; the deopt
re-run-from-args path + `saved_args`; the cache + hotness gate
(`CraneliftLeafJit`, `compiler.rs:2316`); `function_instruction_range`; the seam
(`try_jit_local_leaf`/`op_call`, `lib.rs:11738`/`11771`) -- the black-box
`args -> result` contract still holds for a pure region, so `op_call` interception
is UNCHANGED; what changes is only that C now compiles.

**Changed / extended**:
- `compile_one` -> re-entrant `emit_instrs` over a callee slice, with a
  per-inline-instance label-block namespace (today `state.label_blocks` is keyed
  by raw label `n`, `compiler.rs:396` -- inlining the same/different function
  collides; namespace it per inline frame) and a continuation block for the
  inlined `Return` (today `Return` emits `return_`, `compiler.rs:626`).
- A per-module `label -> FunctionIr` reverse map (extends the `label -> (func,
  arity)` the seam already builds).
- `JitFrame` (S3b+ only): `fcalls` actively decremented + read back (exists,
  unused); a `JITFRAME_YIELD` status (+ `JITFRAME_TRAMPOLINE` at S3c);
  `y_regs` repointed at the process Y-stack (frame-reuse for Y). Note this is the
  SAME frame-layout pressure the notebook flags for `MakeFun3` (needs the process
  pid in the frame, `jit-tier2.md` "MakeFun3" bullet) -- fold a process handle
  into the frame once and both consumers are served.
- The deopt path (S3c only): `JITFRAME_DEOPT` gains a resume-at-IP variant backed
  by the deopt side-table, alongside the S3a re-run-from-args variant.
- `JitFrame.call_stack` (`frame.rs`, reserved, an empty `Vec<usize>` set up in
  `execute_jit`) does NOT go live at S3d -- CORRECTION, spike-proven 2026-07-01
  (`b931d2a3`). This doc originally predicted it would carry the Model B native
  call return-address stack; it does not. A native JIT->JIT call is a real
  Cranelift `call`, so the MACHINE stack carries return addresses, and a
  deopt/exception propagates UP the native chain as the returned status value to
  the OUTERMOST `execute_jit`, which re-runs from saved args (the pure-tree
  re-run gives the interp-identical result + faithful stacktrace with no walk of
  a software return stack). The spike also proved `call_stack` WORKS as a
  bidirectional side-channel across a native call, but nothing in pure S3d needs
  it. It therefore stays RESERVED/dormant until S3c (the impure deopt side-table
  that reconstructs the interpreter `call_stack` for resume-at-IP). No dead
  mechanism was wired.

## Attribution target

The [[jit-tier2]] app-latency rig (the four isolated latency classes, currently
2.9-3.9x dispatch floor) + the in-VM reduction-density delta (currently 18x)
dropping toward parity on the specialized hot paths. The S3a criterion A/B (a
K-swept hot head + leaf helpers, region-vs-interp) is the gate for `unsafe-jit`
clearing ADR-0009 >=20% for the first time on a realistic shape. fib stays the
reported floor, never a gate (it is a recursive head -- S3d territory at best).

## Risks

- **S3a may not clear 20% at realistic K.** If the leaf-call-per-region ratio in
  the real app classes is low, S3a's win is thin and the real win needs S3d
  (fold C's caller in). This is measurable at S3a; treat a null result as the
  deliverable that re-sequences toward S3d, not a failure.
- **The deopt side-table (S3c) is the correctness cliff.** A wrong
  reconstructed `call_stack` at a mid-inlined-callee deopt is a silent BEAM
  divergence (wrong stacktrace / wrong resume). Gate S3c on a stacktrace
  differential across inlined deopt points. Keeping S3a/S3b on
  re-run-from-args + pure regions is what keeps this cliff out of the early
  increments.
- **GC visibility at yield/trampoline (S3b+).** A live Term stranded outside a
  process-owned bank at a safepoint is a UAF. Contained structurally (banks are
  the GC's existing roots; safepoints instruction-aligned; SSA holds no owned
  Terms) but must be proven with a GC-stress run, not assumed. Highest blast
  radius.
- **Code-size / compile-time blowup from inlining.** Bounded by
  `S3_INLINE_BUDGET` + the cycle guard; measure Cranelift compile time per hot
  region (it is paid on the scheduler thread at the hotness trip).
- **Multi-session effort.** S3a-S3b are self-contained; S3c is XL and structural.
  Do not attempt S3c as a single pass, and do not start it before S3a/S3b land
  and measure.

## Dependencies / sequencing

Consumes the [[jit-tier2]] S0-S7 surface + its live-A/B verdict; precedes the
S4-S6 Tier-2 specialization (which stays gated on S3 amortizing re-entry --
specializing a leaf's ALU op does not move the needle while re-entry dominates,
[[jit-tier2]] "Tier 2 core"). Orthogonal to the R6 scheduler program (different
gap). The ADR-0018 trigger has already closed for the app classes; S3 is the
mechanism that acts on it.

## Safe/unsafe

All S3 execution is behind the existing `unsafe-jit` feature gate (default OFF,
ADR 0009): compilation stays safe, only execution needs the gate. S3 adds no new
`unsafe` *surface* beyond the existing shim/execute boundary -- inlining reuses
the same shims; the frame-layout extensions (Y frame-reuse, process handle,
yield/trampoline status) live inside the already-unsafe `execute_jit`/shim
blast-radius module. `unsafe-jit` enters CI only with the S3a >=20% criterion
evidence on a realistic workload (the K-swept region bench), per ADR 0009 s5.

## Open questions (could not close from the code alone)

- **Exact K threshold for the 20% clear.** Needs the S3a bench built and the app
  classes' actual leaf-calls-per-hot-region ratio measured; cannot be derived
  from the code. This is the single biggest unknown and the S3a bench exists to
  answer it.
- **Whether the S3c trampoline ever needs true resume-native** (vs the
  deopt-after-callee collapse). Depends on whether real hot regions repeatedly
  trampoline through the same call site -- a profiling question, unanswerable
  pre-S3c.
- **Whether BeamAsm's non-inlining call ABI (Model B) is the better primary
  strategy than inlining** for DREAM's actual workload mix. The register-transparency
  argument makes inlining clearly simpler for S3a, but if the app classes are
  dominated by large or recursive heads, Model B may dominate sooner than S3d.
  Verify BeamAsm's approach against `~/github/erlang/otp/erts/emulator/beam/jit/`
  before leaning on the comparison; this doc's BeamAsm characterization is from
  general knowledge, not a fresh source read.
- **`ReturnFrame` reconstruction fidelity for deeply-nested inlined deopt**
  (S3c): whether the synthetic-frame deltas fully reproduce the interpreter's
  `caller_y_top` / `return_module` bookkeeping (`lib.rs:11816-11821`,
  `stamp_caller_return_module`, `lib.rs:11841`) across a multi-level inline chain.
  Needs a spike against the real `op_return` path, not resolvable by reading
  alone.

## S3a landing + measured result (2026-07-01)

**What landed** (`perf/jit-tier2`, `crates/dreamvm-jit-cranelift/src/compiler.rs`):
the four change points, exactly as specified in section 7, plus one
generalisation.

1. **Region pre-scan** -- `region_inlinable` replaces the "reject any `Call`"
   pre-scan. It walks the region and rejects whole if a non-inlinable op remains
   (unknown-label `Call`, recursive `Call` caught by the cycle guard, over-budget,
   or any `unsupported_name` op). The head stays interpreter-only on rejection;
   no partial regions.
2. **Label namespace** -- `State.label_blocks` re-keyed `(inline_instance_id,
   label_n)`; `label_or_deopt` and the select-dispatch chains thread the current
   instance id. A callee spliced twice gets disjoint blocks.
3. **`Return`** -- carries `Option<continuation_block>`: `None` for the head
   (real `return_`), `Some` for an inlined body (`jump` to the caller's post-call
   continuation).
4. **Re-entrant `emit_instrs`** -- the per-instruction loop is now a free fn that
   recurses at a `Call`: resolve the callee via a per-module `label -> FunctionIr`
   reverse map, open a fresh continuation block + inline-instance id, recurse on
   the callee slice, then `switch_to_block(cont)` and continue.

**Generalisation vs the doc's "(a) JIT-able leaf".** The predicate is the
RECURSIVE region form: a callee may itself contain inlinable `Call`s (bounded by
the cycle guard + `S3_INLINE_BUDGET = 256`), not only strict no-`Call` leaves.
This is what makes the nested `outer -> mid -> inner` case work and is exactly
what change-point 4's recursion implies; the "JIT-able leaf" wording was the
single-level special case. `CallOnly` (tail) and `CallExt` (cross-module) stay
`unsupported_name`-rejected -- tail-call and cross-module inlining defer to a
later sub-chunk (op_call only, as specified).

**Zero shim changes / register-transparency confirmed.** Y-registers are
addressed relative to the top of the shared Y-stack (`shim.rs` `y_write`:
`slot = y_len - 1 - idx`), so an inlined callee's `Allocate`/`Deallocate` nest
ABOVE the caller's frame exactly like the interpreter's stack discipline -- the
caller's live Y slots survive the inlined call untouched. The
`s3a_inline_preserves_caller_y_frame` equivalence test pins this (an
absolute-addressing bug would clobber the head's Y0 and diverge).

**Correctness (the spine).** Six `tests/equivalence.rs` cases, green both
default and `--features unsafe-jit`: single-leaf inline; caller-Y-frame
preservation across a callee that itself allocates; nested `outer->mid->inner`;
whole-region deopt re-run-from-args (a `put_map_assoc` on a HamtMap deopts INSIDE
the inlined callee -> the whole region re-runs from the head's saved args ->
interp-identical); the cycle guard (a self-recursive head is rejected + stays
correct via interp); whole-region rejection on a non-inlinable callee.

**The A/B (K-swept region-vs-interp, `benches/s3a_region.rs`).** `driver/0`
makes N=50 `op_call head/0`; `head/0` makes K `op_call leaf/2` (a 4-op add leaf);
measured `call_function(driver)` interp vs JIT (median, per driver call, quiet
host, 2026-07-01):

```text
K   interp     jit(region)   jit/interp
1   41.2 us    100.6 us      2.44x SLOWER   (degenerate single-leaf Tier-1 regime)
2   62.4 us     96.5 us      1.55x SLOWER
4   76.6 us    101.9 us      1.33x SLOWER
8  105.0 us     98.5 us      0.94x (6% faster)
```

**The honest verdict: S3a is directionally correct but does NOT clear ADR-0009's
>=20% at realistic K -- a NULL result against the gate.** The region time is
FLAT (~96-102 us across all K): folding K leaves into one region entry removes
their per-call re-entry, so the cost is dominated by the head's OWN per-entry
seam re-entry (~2 us x 50 entries), which does not grow with K. Interp is LINEAR
in K. The two lines cross around K~=7; at K=8 the JIT is only ~6% faster (within
run-to-run noise of break-even -- a repeat run had it 4% slower). At the design's
"realistic K=3-4" the JIT is still 1.3-1.5x SLOWER. `unsafe-jit` is therefore
STILL not CI-ready (the ADR-0009 s5 gate is unmet).

**Why + the re-sequencing (this is the deliverable).** S3a moved the ceiling
from "per leaf call" to "per HEAD call": the head is still entered through the
seam once per `driver` call, paying the full ~2 us `execute_jit` setup (fresh
256-slot `y_stack`, `call_stack` Box, cache/hotness lookups, `function_at_ip`
scan, and then-current frame/context build). Amortising THAT is **S3d** -- fold the head's
own caller in so the head is a native JIT->JIT call, not a seam entry (Model B,
Q2). This is precisely the risk section flagged ("S3a may not clear 20% at
realistic K ... the real win needs S3d"). Recommended next: S3d (native
JIT->JIT call ABI to eliminate the per-head-call re-entry), NOT S3b/S3c -- the
flat-region-vs-linear-interp shape proves the inlining mechanism works; the
residual cost is entirely the seam boundary, which S3b (loops) and S3c
(side-effects) do not touch. Secondary lever: shave the per-entry `execute_jit`
setup itself (reuse the `y_stack`/`call_stack` across entries instead of
per-call allocation) -- a cheaper partial win that also helps every future tier.

## Per-entry scratch reuse (the "secondary lever" -- LANDED, 2026-07-01)

The S3a null attributed the ~2 us/head-entry ceiling to the `execute_jit` seam
setup. To split that cost into "per-call allocation" vs "structural (shim ABI +
frame build + deopt dispatch)", the region-local `y_stack` (a fresh
`vec![Term::nil(); 256]`) and the reserved `call_stack` (`Box<Vec<usize>>`) are
now drawn from a per-thread free-list (`JIT_SCRATCH_POOL`) instead of being
allocated per call. Behaviour-identical -- NOT the S3b frame-reuse (the Y-stack
stays region-local, not process-owned / not GC-visible); a pure allocation opt.

Correctness rests on three facts: (1) a free-list, not a single slot, because
`execute_jit` re-enters on deopt (`call_function` -> op_call seam ->
`execute_jit`) and each live entry needs its own buffer; (2) the invariant
`y_stack[y_len..cap]` is always nil (maintained by shim_allocate/deallocate), so
recycling only needs to drop the live slots `[0..y_len]` -- zero on the common
`y_len==0` OK return; (3) `shim_allocate` `ptr::write`s nil WITHOUT dropping, so
the recycle MUST drop any leftover live Terms (a deopt/exception can leave
`y_len>0`) to avoid a leak. Full crate suite green both feature configs
(45 unsafe-jit / 43 default), stable across repeated runs (pool + global-factory
re-entry ordering).

Same K-swept A/B, same host, immediately after (median per driver call):

```text
K   interp    jit BEFORE  jit AFTER(reuse)  after vs interp
1   41.1 us   100.6 us    55.4 us           1.35x SLOWER (degenerate single-leaf)
2   62.4 us    96.5 us    55.2 us           0.88x (12% faster)
4   76.3 us   101.9 us    55.8 us           0.73x (27% FASTER -- clears 20%)
8  106.4 us    98.5 us    55.6 us           0.52x (48% FASTER -- clears 20%)
```

**Result: a banked partial win AND it flips the S3a verdict at realistic K.**
The JIT region time dropped from ~98 us to a flat ~55 us for N=50 head entries:
~0.86 us/entry saved out of the ~1.96 us per-entry cost -- the per-call
allocation was ~44% of the seam re-entry (>> the 15% "banked win" bar). Interp is
unchanged (no interp-path change), confirming the delta is real, not
environmental. The residual ~1.1 us/entry is STRUCTURAL (shim ABI + frame build +
cache/hotness lookups + `function_at_ip` scan + deopt dispatch).

**Revised S3a verdict:** with scratch reuse, S3a **clears ADR-0009's >=20%
region-vs-interp at realistic K** (K=4: 27% faster; K=8: 48%; K=2: 12%, just
under; K=1: still slower -- the degenerate single-leaf regime, expected). The
ADR-0009 s5 evidence the doc asked for is now on the table. Flipping `unsafe-jit`
into CI is still a stewardship + full-acceptance-suite decision (not just this
microbench), so it is RECOMMENDED, not unilaterally flipped.

**S3d is still the deeper lever but no longer strictly required for the gate.**
The remaining ~1.1 us/entry is the structural seam cost; S3d (fold the head's
caller in so the head is a native JIT->JIT call, not a seam entry) removes it
entirely and would also rescue the low-K / K=1 regime. Sequence S3d next for the
structural residual; the scratch reuse banked the allocation half cheaply and
helps every future tier (Tier-2 included).

## S3d landing + measured NULL (2026-07-01) -- and the corrected attribution

**S3d native JIT->JIT calls LANDED behind `unsafe-jit`** (`compiler.rs`): a hot
function's repeatedly-called (>=2x, v1 policy) pure callees compile as separate
functions reached by a real Cranelift `call` over the shared `JitFrame`
(register-transparent), status propagated up the native chain, deopt/exception
re-run at the OUTERMOST `execute_jit`. The transitive-purity gate + a
deopt-inside-native-callee differential are green (47 equivalence tests under
`unsafe-jit`). The mechanism is correct.

**The K=1 A/B is a NULL: S3d does not beat S3a+reuse.** The `s3d_region` bench
puts a JIT'd `outer` (one seam entry) native-calling `head` N=50 times (the
caller-fold), K leaf helpers per head. Same host, back-to-back with `s3a_region`:

```text
K   interp     s3a+reuse jit   s3d jit     (s3d vs interp)
1   40.6 us    55.3 us         55.8 us     1.37x SLOWER  <- the regime S3d targets
2   62.4 us    56.7 us         56.4 us     0.90x
4   76.2 us    55.4 us         56.3 us     0.74x
8  104.5 us    55.7 us         56.3 us     0.54x
```

S3d == S3a+reuse within noise at every K. K=1 is NOT rescued. A deopt counter
confirmed the native calls execute natively (ZERO re-runs) -- the null is real,
not a hidden interp fallback.

**Corrected attribution (the actual finding).** Scaling `n_head_calls` 50->200
moved the JIT leg only ~1.5-1.7x (not 4x), exposing a large FIXED floor: the
`call_function` PROCESS SETUP (~40 us) that BOTH legs pay (it is why interp K=1
is also ~40 us). Above that floor the JIT compute is ~15 us flat (native
execution is cheap and K-insensitive); interp compute scales (0 at K=1 -> ~64 us
at K=8). So:

- The residual per-head cost S3d set out to remove -- the SEAM ENTRY -- was
  ALREADY small after the [[per-entry scratch reuse]] (which banked the per-call
  256-Term `y_stack` + `call_stack` malloc, ~44% of the pre-reuse cost). The
  earlier "~1.1 us/entry is structural seam cost" attribution was CONFOUNDED by
  the process-setup floor; the truly removable seam cost was the allocation, and
  scratch-reuse already took it.
- What S3d cannot touch -- and what dominates the JIT compute -- is Tier-1 SHIM
  EXECUTION (each `Move`/`GcBif2` is a shim call doing the real `Term` work). At
  K=1 the native execution of 50 tiny heads still costs ~15 us of shims, which is
  worse than interp's near-zero compute hidden under its own floor. Removing 49
  of 50 seam entries (S3d) changes nothing because the seam entries were not the
  cost.

**Verdict against the ratified kill criterion:** S3d ships only if it BOTH (a)
brings K=1 to >= interp parity AND (b) beats the "raise `S3_INLINE_BUDGET`"
stopgap. It does NEITHER (K=1 stays 1.37x slower; it equals S3a+reuse). So as a
PERF lever S3d is a NULL. The banked win remains **S3a + scratch reuse** (clears
20% at K>=4). The next real lever is **Tier-2** (unbox `Term`, type-specialize,
eliminate shim calls) -- exactly what [[jit-tier2]] "Tier 2 core" reserved; S3
was gated as the re-entry amortizer, and the re-entry turned out already
amortized by scratch reuse.

**Keep vs revert the S3d code:** it is correct, tested, gated (`unsafe-jit`),
and does NOT regress S3a (single-call callees stay on the inline path). It is
the prerequisite for the RECURSION class (a native self/mutual call, still
needing S3b reduction accounting) -- fib territory, report-only. Recommend
KEEPING it as the native-call foundation while banking S3a+reuse as the shipped
perf win and re-sequencing the perf program to Tier-2. Do NOT chase S3d further
as a straight-line dispatch win; the measurement says the win is not there.

## S3d vs the budget-bump stopgap, swept by HEAD SIZE (2026-07-01) -- the decisive A/B

The tiny-head `s3d_region` null was the wrong regime (a tiny head always favors
inline: no call cost, no code blowup). The decisive question: is there a
REALISTIC head size where inlining N copies blows code size / i-cache so the
native call (1 copy + N cheap calls) wins? `s3d_budget_ab` answers it -- `outer`
calls `head` N=50x, head is `M` real `GcBif2` adds, M swept; the SAME module is
lowered NATIVE (default) or INLINE-N-copies (`DREAM_JIT_FORCE_INLINE=1
DREAM_JIT_BUDGET=2000000`, bench-only env knobs, `s3_inline_budget` /
`force_inline_only`). Same host:

```text
M (head ops)   interp     jit-native   jit-inline
4              38.4 us     57.5 us       51.0 us
16             58.9 us     56.4 us       51.7 us
64             90.3 us     56.7 us       50.3 us
256           212.2 us     57.5 us       52.5 us
```

**Three findings.**
1. **The JIT is a REAL win over interp at realistic head sizes.** Both JIT
   lowerings are ~flat ~50-57 us while interp scales with M (native arithmetic is
   cheap; interp pays per-op dispatch). At M=64 the JIT is 1.6x interp; at M=256
   it is 3.7x (57 vs 212 us). The earlier tiny-head `s3d`/`s3a` nulls (K leaves of
   4 ops) MASKED this -- they were dominated by the ~40 us `call_function`
   process-setup floor. So **S3a + scratch reuse is a genuine win for realistically
   sized hot functions**, not just K>=4-of-tiny-leaves.
2. **INLINE (budget-bump) beats NATIVE-call at EVERY size**, ~5-6 us (~10%),
   including M=256. The i-cache-blowup-favors-native hypothesis did NOT
   materialize: a tight-loop microbench caches even the ~320 KB inlined body
   (L2/L3), so inline's only "cost" is amortized cache misses (small) while
   native pays 50 real call overheads (register spill/reload around each) --
   which dominates. Native-call does NOT win at any realistic size here.
3. Therefore, on RUNTIME, **native-call (S3d) is a NULL vs the budget-bump**:
   raising `S3_INLINE_BUDGET` so S3a inlines the repeated head is both simpler
   and ~10% faster.

**What the microbench cannot measure (native-call's only real edge):** code SIZE
and Cranelift COMPILE TIME. Inlining head 50x is 50x the IR (M=256 -> a ~12800-op
Cranelift function, ~320 KB of code) compiled on the scheduler thread at the
hotness trip; native-call compiles head ONCE. The tight-loop bench amortises both
(compiled once, code stays hot), so it cannot see the compile-time cost or the
multi-region code-cache pressure a real app with many large hot functions would
feel.

**Verdict + the policy correction the data forces.** As a straight RUNTIME
dispatch lever, S3d is a NULL -- inline wins whenever it fits. The v1 policy
(">=2 calls -> native") is therefore RUNTIME-SUBOPTIMAL: it native-calls small
repeated heads that would be ~10% faster inlined. The bench-driven policy is:
**inline whenever it fits the budget (faster); native-call ONLY as the fallback
for callees that CANNOT be inlined** -- over-budget (code-size safety valve to
avoid a 50x-copy Cranelift blowup) or recursive (native self/mutual call, needs
S3b). That matches the "OR over-budget" half of the ratified policy and DROPS the
">=2x -> native" preference. Shipped runtime win: **S3a + scratch reuse + a raised
`S3_INLINE_BUDGET` for repeated heads**. S3d is retained as the over-budget /
recursion fallback, not chased as a runtime win.
