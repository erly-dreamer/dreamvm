# JIT tail-call cycles (mutual / cyclic TAIL recursion) -- native lowering

- **Lever**: JIT-compile multi-function TAIL cycles -- `p` tail-calls `q`, `q`
  tail-calls `p` -- so the universal OTP tail-call idiom runs native instead of
  deopting the whole caller to the interpreter. This was the documented
  REMAINING frontier of the JIT S3 inter-function-call arc ("Still deferred: it
  needs the recursion-mode reduction-yield machinery extended to tail loops").
- **Branch**: `perf/jit-tailcall-cycles`
- **Status**: LANDED (2026-07-06). The `tailchain` row in the PERF-PARITY
  LEDGER (~37-58x off C BEAM before this, the single biggest measured JIT lever)
  is the headline workload.

## The key finding: a tail-cycle is just a recursion SCC over `CallOnly` edges

The whole Shape-1 / mutual-recursion substrate -- batch-compile (`compile_scc`),
the burst clamp, `JITFRAME_UNWIND` + `shim_spill_frame`, the interp
`reconstruct_unwind_and_resume` -- is edge-type-AGNOSTIC. A non-tail recursion
SCC is a set of functions closed over non-tail `Call` edges; a tail-call CYCLE
is a set of functions closed over tail `CallOnly` edges. The only thing that
made tail cycles "still deferred" was that the SCC BFS walked ONLY `Call` edges,
so a pure tail cycle was never detected as an SCC and fell through to the
acyclicity guard (`native_callable`), which correctly REJECTED it (an unbounded
native tail chain with no yield point would monopolise the scheduler).

So the increment is: (1) admit `CallOnly` edges in the SCC scan, (2) admit a
member `CallOnly` in `recursion_admit`, (3) one emit arm for a member
`CallOnly`. Everything else is reused unchanged.

## Why the existing unwind machinery is already correct for tail calls

The interp reconstruction (`reconstruct_unwind_and_resume`, `UnwindEntry::TailCall`)
was BUILT for the tail-call case (it pushes NO entry frame -- true tail
semantics). The spill shim `shim_spill_frame(.., len)` with `len = 0` produces
an empty-frame `UnwoundFrame { resume_ip, y_frame: [] }`. So a tail-cycle
burst exhaustion produces exactly ONE spill record:
`{ resume_ip: callonly_ip, y_frame: [] }`, the reconstruction sets
`process.ip = callonly_ip` (no entry frame, no Y growth), and the yield-vs-
continue decision runs unchanged. No interpreter-side change was needed.

The soundness argument, point by point:

- **Stack-safe.** Each native tail call is a real Cranelift `call` (the S3e
  ABI), so the native machine stack grows one frame per call. The burst clamp
  (`recursive` -> `min(fcalls, JIT_RECURSION_BURST)`) bounds the depth: every
  native call charges >= 1 reduction (per-block CFG-exact), so depth <= burst.
  Worst case at the shipped 4096 cap: ~4096 native frames.
- **Yield-safe.** When `fcalls <= 0` at a member `CallOnly`, the codegen
  branches to the frame-less unwind (`resume_ip = callonly_ip`, `len = 0`). The
  interpreter resumes at the `call_only`, re-enters the JIT hook on the next
  `op_call_only`, and gets a fresh burst -- or yields if the real budget is
  spent. Identical to the non-tail recursion cadence.
- **GC-safe.** A tail call has an empty live Y frame (`y_open == 0`,
  admission-fenced and a BEAM invariant: `call_only` has no frame, `call_last
  N L D` lowers to `Deallocate(N) + CallOnly`). So the spill moves no Terms;
  the live state is the process X bank (already a GC root). The cycle's args
  ride in X across every native call and every unwind.
- **Reduction-exact.** The per-block CFG-exact charge (already ON for every
  recursion-mode region) bills each member's body exactly like the interpreter's
  per-dispatch charge, the `CallOnly` (cost 1) included. JIT reductions ==
  interpreter reductions on the taken path.
- **No own-frame spill on a propagated unwind.** A tail call has no
  continuation, so when a callee unwinds the caller FORWARDS the status without
  spilling -- only the innermost budget-spent site produces a spill record.
  This is the one codegen difference from the non-tail `Call` arm (which spills
  its own frame at `call_ip + 1` to record its continuation).

## Admission (the self-tail exclusion)

The one subtlety: a pure SELF-tail loop (`f` tail-calls `f`, `|S|==1`) must NOT
enter recursion mode. It is the S3b native reduction-yielding LOOP backedge (a
tight in-function JUMP, not a native call) -- routing it through the recursion
burst path would pay a native call per iteration instead of a jump (a measured
~28% S3b win forfeited). The admission distinguishes by the SOURCE of the edge
to the head:

- a NON-TAIL `Call` edge to the head (self or from another member) -> admit
  (increments 1/2),
- a `CallOnly` edge to the head from a DIFFERENT member -> admit (the
  multi-function tail cycle),
- a `CallOnly` edge to the head from the head ITSELF -> sets NEITHER (S3b owns
  it).

So `jit_tailchain`'s `ping`/`pong` (each tail-calls the OTHER) admits; a plain
self-tail accumulator loop does not.

## What stays on deopt

A tail cycle still rejects (the whole SCC falls back to the interpreter, which
is always correct) when a member's body:

- makes a cross-module `CallExt`/`CallExtOnly` (recursion mode + cross-module
  call cannot coexist -- pinned by `tail_cycle_reaching_an_unsupported_op...`),
- reaches any other unsupported / impure Tier-1 op,
- has a non-empty live Y frame at the `CallOnly` (the defensive fence; never
  observed in valid BEAM),
- or the SCC exceeds `RECURSION_SCC_MAX` members.

A head that merely tail-calls into a cycle member (e.g. `jit_tailchain:run/1`
tail-calls `ping`) stays interpreter-only itself (its tail target's tree is
cyclic), but the interpreter's `op_call_only` routes the member into the JIT
hook, so the cycle still runs native. The bench measures: tiny interpreted
entry + the native cycle (the bulk).

## Validation (the 4-part gate, GREEN)

1. **Differential** (constructed-IR, `tests/equivalence.rs`): the flipped 2-
   function mutual cycle (shallow + deep + entry-via-the-other-member), a
   3-function cycle, and a heap term surviving the cycle incl. burst unwinds --
   each diffing JIT vs interpreter. Plus the successor negative pin (a
   `CallExt` in a member rejects the SCC).
2. **Activation** (real-`.beam`, `crates/dreamvm/tests/jit_tailchain_activation.rs`):
   drives `jit_tailchain:run/1` through `Vm::call` and asserts
   `recursive_scc_lowerings()` INCREASED -- the ping/pong SCC really did
   batch-compile, not a silent deopt.
3. **No regression**: the full JIT crate suite (124 tests) stays green,
   including the S3b self-tail loop, the S3e acyclic tail chain, the non-tail
   recursion (increments 1/2), reduction-accounting, fairness, and the live-
   hook tests.
4. **Perf**: `bench_tailchain` + the `scripts/perf-throughput.sh` `tailchain`
   row are the end-to-end signals. NOT headlined from a single timed run (per
   the perf discipline: marked "needs quiet-host A/B"); the change is structural
   and may need burst-tuning to show its wall-clock win.

## Perf discipline note

The initial structural tail-cycle landing was followed by the focused
tailchain passes in `docs/perf/runs/jit-tailcycle-lattice-cache-2026-07-07.md`,
`docs/perf/runs/jit-tailcycle-fused-loop-2026-07-07.md`, and
`docs/perf/runs/jit-tailcycle-cold-rebox-2026-07-08.md`. The burst sweep kept
the default `DREAM_JIT_RECURSION_BURST=4096`, and the latest fused two-member
path keeps raw `(N, Acc)` on the hot member edge while reboxing only in the
cold budget-spent block. That focused A/B moved
`jit_tailchain:run/1 100000000` 360.6 ms -> 275.5 ms and cut retired
instructions 9.8484B -> 5.3748B.

## v0.8 conflict check

Done. The JIT is a native-boundary consumer; tail-call cycles are JIT-internal
(admission + codegen, reusing the existing unwind/spill ABI). `BifReturn` /
`apply_fun` (owned by a v0.9 redesign) are untouched -- the increment routes
through the existing `LeafJitOutcome::Unwound` / `reconstruct_unwind_and_resume`
mechanisms. No conflict -- proceed.

## What remains for the next JIT increment

- A burst sweep tuned for the tail-cycle body cost (the fib sweep set 4096; a
  tail cycle may prefer a different cap).
- `young_alloc_pressure` at the backedge (mirrors the S3b / non-tail recursion
  residual -- a thread-local alloc-pressure yield to bound peak young-gen for a
  heavy-allocating tail cycle).
- A tail cycle MIXED with a non-tail self/member `Call` in the SAME SCC (a
  member that both tail-calls and body-calls partners) -- admission handles it
  (both edge types walk), but the reduction / burst interaction at the mixed
  sites is not yet separately pinned by a differential case.
- NESTED cross-module calls inside a tail-cycle member (recursion mode +
  `CallExt` coexistence) -- out of scope here; the whole SCC rejects today.
