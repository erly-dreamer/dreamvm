# gravy-jit branch evaluation: one salvage, four discards

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

The off-host `gravy-jit` branch carried a set of JIT changes reported with large
speedups. Two problems made those numbers untrustworthy: they rode on top of the
JIT-bench **epoch-recompile artifact** (each `b.iter` recompiled via Cranelift, so
the benches measured compile time; see the bench fix that stabilises a shared
`Arc<DreamModule>` + per-module `Arc<CodeLoadEpoch>`), and the optimisations were
never measured *individually*, so it was impossible to tell which idea (if any)
actually helped.

This note re-evaluates each idea from scratch on current main: re-implemented
clean (not cherry-picked), measured in isolation with `instructions:u` on the
epoch-stable harness, or (where a code-reading verdict is decisive) confirmed
against the existing lowering. The gravy commits are treated as a list of ideas,
not patches to adopt.

## Verdict table

| Idea | Verdict | Mechanistic reason |
|---|---|---|
| `native_yield` self-tail backedge fix | **SALVAGED** (integrated) | Real correctness bug: a compiled self-tail loop's backedge yielded whenever the reduction budget was spent, ignoring `native_yield_allowed`, so at a non-resumable seam (`Vm::call` / boot-eval) it emitted an unresumable `Yielded`. This is the `jit_call_paths` `jit_callext/jit` `CallError(Yielded { resume_ip: 19 })` panic and the A0 run-record known-issue. Fix gates the yield on `spent && native_yield_allowed` and threads the real flag through. |
| Inline type tests (`IsAtom`/`IsNil`/`IsList`/`IsNonemptyList`) | **DISCARD** (no measured benefit) | Correct and clean (mirrors main's existing inline-`IsInteger` idiom), but the representative list workload shows no change: the guard-bearing list code is `interpreter_only`, so the inline codegen is never emitted. See numbers below. |
| Inline `=:=` / `=/=` fast-path | **DISCARD** (already covered / not exercised) | Main **already** inlines proven-fixnum exact (in)equality via `emit_fixnum_cmp` (`compiler.rs` `IsEqExact`/`IsNeExact` arms). Gravy's word-identical shortcut only touches the *non-fixnum* residue (atoms/floats/heap), which no standard JIT-admitted fixture exercises: same `interpreter_only`/lattice story as the type tests. |
| arith/cmp BIFs by-reference | **DISCARD** (regression) | `Term` is `repr(transparent)` over a single 8-byte `u64`. Passing `&Term` forces Cranelift/the interpreter to spill the register-resident word to a stack slot and reload through the pointer per access, and inhibits value tracking: a fixnum-hot-path regression to save a refcount bump that only exists on the cold boxed path. The diff even turns `bif_unary_plus`'s `Ok(a)` (move) into `Ok(a.clone())`. |
| `JitScratch` `x_regs` prealloc | **DISCARD** (no production consumer) | Only removes the per-call `vec![Term::nil(); X_REG_COUNT]` on the `run_or_interpret` **standalone** path (tests/benches/defensive fallback). The live daemon seam already reuses the process X bank (the frame-reuse win) and never allocates this scratch, so the change is a bench-only micro-opt. |

## Inline type-tests measurement (the one that got a full A/B)

Re-implemented cleanly and unit-correct (179/179 `dreamvm-jit-cranelift` tests
green under `unsafe-jit`; bit-math verified against the tag encoding: `TAG_ATOM =
0b011`, `TAG_CONS = 0b001`, `NIL_WORD` is `TAG_SPECIAL` so `IsAtom` correctly
excludes nil; all atoms are immediates post-#40 so the tag test is complete).

`instructions:u`, `taskset -c "$WORK_CPUS"`, boot-floor-subtracted, 5 reps (per-rep spread
~0.002%), workload `sieve:run/1 16000` (list-guard-heavy):

| binary | sieve `instructions:u` (median) |
|---|---|
| baseline | 4,175,638,001 |
| inline type-tests | 4,175,219,251 |

Delta 418,750 = **0.0100%**: inside noise. No benefit.

**Root cause.** `sieve/1` and its list-comprehension helper are recursive, and
per `jit-admission-policy.md` recursive functions are marked `interpreter_only`:
they never reach the JIT, so the inline guard codegen is never emitted for the
hot list traversal. On top of that DREAM's fixnum/type lattice already elides
guards it can prove. The codegen opt has **no current JIT-admitted consumer** on
our corpus.

Per the jit-tier2 "identify a CURRENT hot workload" bar, hand-crafting an
artificial guard-heavy fixture to manufacture activation would not be a valid
justification. "No standard fixture JIT-exercises this" is the verdict.

The clean implementation is preserved in the git stash `inline-type-tests-wip`
(adds `ATOM_TAG`/`CONS_TAG` to `dreamvm_term::fixnum` and inline `IsAtom`/`IsNil`/
`IsList`/`IsNonemptyList` arms with a shim fallback for non-X/Literal operands),
in case a future JIT-admitted, guard-heavy workload appears and gives it a
consumer.

## Why the codegen micro-opts are inert here

The through-line for the four discards is that our admission policy and lattice
already capture or bypass what these opts target: the guard-/comparison-heavy hot
code is recursive (`interpreter_only`), proven-fixnum comparisons are already
inlined, and the live execution seam already avoids the allocation the scratch
change removes. The off-host "gains" were the epoch artifact plus never measuring
each idea alone. The single real find on the branch was the `native_yield`
correctness bug, which is integrated onto main (the self-tail backedge fix that
gates the yield on `native_yield_allowed`).
