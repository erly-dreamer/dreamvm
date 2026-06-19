# 0017: JIT Tier 2 scope -- go/no-go for v0.6

Status: Accepted (amended by ADR 0018; bar-reframed by ADR 0019)
Date: 2026-06-12

> **Amended by ADR 0018 (2026-06-13).** After the post-N3 re-measurement
> and the A4/A5 dispatch audits, ADR 0018 re-evaluates this ADR's Tier-2
> trigger: it stays DEFERRED (fib's now-pure-dispatch residual does *not*
> arm it), refines the trigger to require interpreter-side dispatch levers
> (instruction encoding, IR instruction count, switch->threaded dispatch)
> to be exhausted *before* a dispatch-attributable residual counts as
> Tier-2 territory, and supplies the perf-bar reframing this ADR deferred
> (the fib pure-dispatch microbench is gated at best-achievable-by-
> interpreter, not 1.5x). Both ADRs apply; read 0018 for the current
> trigger.

## Context

The v0.6 perf gate (`docs/stewardship/performance-bar.md`,
`docs/design/02-roadmap.md`) requires "comparable-or-better performance
vs C BEAM on the named workloads" -- no workload more than 1.5x slower.
DREAM ships a Tier 1 Cranelift JIT (`dreamvm-jit-cranelift`,
non-specialised, leaf-function, shim-dispatch) plus a `dreamvm-types`
type lattice built to feed a future Tier 2. Both crate scope docs, the
roadmap table, `performance-bar.md`, and the backlog have carried "JIT
Tier 2" as a v0.6-CONTINGENT item with an *open* trigger: does v0.6 need
type-specialised JIT to hit the bar, or does the interpreter path reach
it with JIT deferred?

The substrate sessions settled the *sequencing* informally
(substrate-first) across `dreamvm-jit-cranelift.md`, `dreamvm-types.md`,
`plan.md`, and `backlog.md`. This ADR consolidates that into a single
adjudicated decision, attaches the missing external evidence (what C
BEAM's own JIT actually buys), and -- the part the scattered notes did
not do -- adjudicates whether the **perf bar itself** is realistic and
what "comparable to C BEAM" must mean given that C BEAM ships BeamAsm.

### The measured gap (DREAM today)

Single-scheduler `dream run` vs OTP 29.0.1 `erl`, in-process compute
ratios (`docs/process/perf-throughput-2026-06-12.md`,
`substrate-progress-2026-06-12.md`); correctness equality-checked on
every workload, so these are pure performance gaps:

| workload   | ratio (D-cmp / C-cmp) | verdict |
|------------|-----------------------|---------|
| factorial  | 0.68x -> ~0.60x       | PASS (DREAM faster; bignum-bound) |
| gen_server | ~17.5x                | FAIL |
| ring       | ~98x                  | FAIL |
| fib        | 125x -> **~66x** (post A1+A2 dispatch wins) | FAIL |
| sieve      | ~1513x                | FAIL |

Three independent substrate analyses (the evidentiary spine of ADR
0013) trace the FAILs to a **single root cause below the JIT**: `Term`
is a 56-byte boxed enum with a manual `Clone`/`Drop`, not an immediate
tagged machine word. fib's clones are 100% `Int` clones; sieve is a
`Box` per cons cell; 214 kB/idle-proc (down from 248) is the wide-slot
tax on every per-process term store. The interpreter's data
representation, not the absence of a specialising JIT, is the gap.

### What C BEAM's JIT actually is and buys (the decisive evidence)

The mandate's key question: if OTP's own production VM needs BeamAsm to
hit its perf, DREAM likely does too for parity. The OTP source answers
it directly, and the answer points the other way.

**BeamAsm is a load-time template / copy-patch JIT, not an optimizing
compiler.** From `~/github/erlang/otp/erts/emulator/internal_doc/
BeamAsm.md:33-35`:

> "BeamAsm does hardly any cross instruction optimizations and the `x`
> and `y` register arrays work the same as when interpreting BEAM
> instructions."

It uses asmjit to emit, at load time, a per-instruction native code
template specialised on the instruction's argument types (the example
at `BeamAsm.md:55-58` is `emit_is_nonempty_list` -- a `test` + `jne`).
Static register allocation pins process state into callee-save
registers (`rbx`/`r13`/`r14`/`r15`, `BeamAsm.md:72-82`); the compiler's
original register allocation is reused (`BeamAsm.md:69-71`). There is
**no optimizing IR, no inlining, no trace/method specialisation, no
PGO.** Its entire job is to *delete the interpreter's dispatch
overhead* and bank per-argument-type specialisation -- the two things
the OTP interpreter pays that native code does not.

**What that buys, measured by OTP themselves** (`BeamAsm.md:525-533`,
corroborated by erlang.org/blog/the-road-to-the-jit and
erlang-solutions.com performance testing):

> "Anything from no difference to up to four times as fast is possible."

- JSON (Jason/Poison): +30% to +130%, **average ~+70%** (~1.7x).
- Estone suite: ~+50% aggregate; pattern-matching up to +170% (~2.7x),
  huge-message / communication-bound workloads ~no change.
- RabbitMQ: +30% to +50% more messages/sec.
- Computation-heavy gains are the large end; communication-heavy
  workloads are ~flat.

So **BeamAsm contributes roughly 1.3x-2x on average over the OTP
interpreter, up to ~4x on the most compute-bound, ~1x on
message-bound** -- for ~10% larger loaded code.

### The synthesis the scattered notes were missing

The perf bar's "comparable to C BEAM" implicitly means *BeamAsm-enabled
C BEAM* (the `erl` oracle in the harness is the default JIT build). Put
the two facts together:

- BeamAsm's contribution to C BEAM's speed: **~2x** (average; ~4x best
  case, ~1x on message-bound).
- DREAM's current gap to that same C BEAM: **17x-1500x**.

DREAM's gap is **one to three orders of magnitude larger than the
entire contribution a copy-patch JIT makes.** A BeamAsm-class JIT
closes a ~2x interpreter-dispatch gap; it cannot close a 66x-1500x gap,
because that gap is not dispatch-template overhead -- it is the boxed
`Term` paid by *every* value move, which native code emitted over a
boxed `Term` still pays (the shims still `Clone`/`Drop` the 56-byte
enum). Tier 2 specialises already-emitted machine code; it cannot
recover a representation cost the interpreter, the JIT shims, and every
deopt path all still carry.

This is the load-bearing inference: **the dominant DREAM gap lives in
the interpreter's data representation, exactly where N3 (narrow tagged
`Term`, ADR 0013) + the dispatch-loop series + multi-scheduler (ADR
0014) attack it -- and exactly where a template JIT does not help until
the representation is already narrow.** Even C BEAM proves this by
construction: BeamAsm reuses the *same* immediate-tagged `Eterm` the
OTP interpreter uses; the JIT is fast *because the interpreter's term
representation was already fast*, not instead of it.

## Decision

**DEFER JIT Tier 2 out of the v0.6 critical path. The v0.6 perf bar is
pursued on the interpreter path: narrow `Term` (ADR 0013, N0-N5) +
the dispatch-loop win series (A1-A5) + multi-scheduler (ADR 0014).
Tier 2 (type-specialised dispatch + the `dreamvm-types` lattice
consumer) stays CONTINGENT.**

This is a DEFER (engineering-bounded, per
`scope-and-completeness.md`), not an out-of-domain cut. JIT is
in-domain for DREAM (it ships at v0.4 and the roadmap names Tier 2);
the reason it does not land in v0.6 is concrete and measured, not "we
will get to it later."

### The DEFER reason (concrete, measured)

The measured root cause of all four FAIL workloads is the 56-byte boxed
`Term` (three converging analyses, ADR 0013), which is *below* the JIT.
A copy-patch JIT's entire contribution is ~2x (BeamAsm, measured by
OTP); DREAM's gap is 17x-1500x. Optimizing emitted machine code cannot
recover a representation cost the interpreter and every JIT deopt path
still pay. Spending Tier 2 effort before the representation is narrowed
optimizes on top of the wrong substrate. The substrate program (N3 +
dispatch + multi-scheduler) attacks the measured cause directly; it
must land and the bar must be RE-MEASURED before any JIT-tier decision
is even adjudicable.

This is consistent with `performance-bar.md`, which already names Tier
2 as "the lever **if** Tier 1 + LatencyPolicy + multi-scheduler does
not meet it" -- i.e. explicitly downstream of the substrate baseline.
Deferring Tier 2 honors the bar; it does not deviate from it.

### The trigger that pulls Tier 2 back in

Tier 2 becomes v0.6-IN if and only if, **after** the substrate wins
(ADR 0013 N0-N5, ADR 0014 multi-scheduler, the A-series dispatch work)
have landed and `scripts/perf-throughput.sh` has been RE-MEASURED under
the multi-scheduler daemon runtime (not single-scheduler `dream run`):

- a named workload class still misses the 1.5x bar, **and**
- a profile attributes the residual gap to interpreter dispatch /
  per-instruction overhead that type-specialised native dispatch would
  remove (as opposed to GC, allocation, message-passing, or scheduling
  cost, which Tier 2 does not address).

If the residual gap is attributable to a cause Tier 2 does not fix,
Tier 2 still does not trigger and the relevant substrate lever (GC
arena C4, scheduler work-stealing, etc.) is the answer instead.

### "Tier 2", precisely (so the trigger is actionable if it fires)

For the record, should the trigger fire, Tier 2 is **not** an
optimizing compiler and **not** a trace/method JIT. Matching the
reference DREAM must stay compatible with, Tier 2 is a BeamAsm-shaped
step up from Tier 1:

1. **Non-leaf `Call`/`CallOnly`/`CallExt` support** -- a JIT->JIT and
   JIT->interpreter call ABI and frame mechanism (deferred from Tier 1,
   `dreamvm-jit-cranelift.md`). This is the single biggest coverage
   gap; most real functions are non-leaf.
2. **Type-guarded specialisation via `dreamvm-types`** -- emit a type
   guard + a specialised fast path (e.g. small-int arithmetic inlined
   to a tagged-word ALU op) with a deopt to the generic shim on guard
   failure. This is the "specialize each instruction on argument types"
   BeamAsm does at load time, done as a guard tree in DREAM. It is only
   worth anything *after* N3, because the specialised path operates on
   the narrow tagged `Term`; over a boxed `Term` there is nothing to
   specialise to.
3. **Per-call-site stack maps + JIT reduction accounting** -- already
   named as Tier 2 design hooks (`JitFrame::fcalls`, the Y->X
   pre-materialisation note). Reduction accounting at the JIT tier is a
   *correctness* item (a JIT'd backward-branch loop can spin without
   yielding) and stays v0.6-IN independent of this DEFER -- it is not
   gated on the perf trigger.

What Tier 2 is explicitly **not**: cross-function inlining, an
optimizing SSA pass beyond Cranelift's own, PGO, or a tracing JIT. DREAM
mirrors BeamAsm's "hardly any cross-instruction optimization" posture;
a heavier optimizing JIT is out of v0.6 scope and would need its own ADR
with its own measured trigger.

### Sequencing vs N3

Strict: **N3 (and the rest of ADR 0013's N0-N5) lands first, full
stop.** Tier 2 cannot be designed against the term representation until
that representation is the narrow tagged word -- the guard tree, the
specialised fast paths, and the JIT shims all target `Term`'s in-memory
encoding. Sequence:

1. ADR 0013 N0-N5 (narrow `Term`) + ADR 0014 (multi-scheduler) +
   A-series dispatch wins. *(substrate)*
2. RE-MEASURE `perf-throughput.sh` under the multi-scheduler daemon.
3. Adjudicate the trigger per workload class.
4. Tier 2 only if the trigger fires, and then designed against the
   landed narrow `Term`.

## The perf bar itself -- is it realistic? (roadmap finding)

The mandate asks whether "comparable to C BEAM (with BeamAsm)" is
achievable for v0.6 by any path short of a mature optimizing JIT. The
evidence says: **yes, but only via the interpreter, and the bar's
framing needs one honesty note rather than a number change.**

The reasoning:

- C BEAM's speed on the named workloads is "OTP interpreter speed times
  ~1x-2x (BeamAsm)". DREAM does not need to *out-engineer* BeamAsm; it
  needs its **interpreter** to land within ~1.5x of the *BeamAsm-enabled*
  total. Because BeamAsm itself is only ~2x over the OTP interpreter, an
  interpreter that reaches OTP-interpreter-class throughput is already
  within ~2x of BeamAsm-C-BEAM on most workloads -- inside or adjacent to
  the 1.5x bar without DREAM ever shipping a JIT.
- The wins so far corroborate that the interpreter is the right lever:
  A1+A2 (dispatch hoist + inline small-int arithmetic, *interpreter*
  changes, no JIT) already moved fib 125x -> ~66x (~1.9x ratio
  improvement). The same series plus N3 (which makes small-int moves a
  register operation and kills the drop glue -- the *measured* dominant
  fib cost) is the credible path to the bar on fib/ring/gen_server. sieve
  (1513x) additionally needs the C4 arena cons cells (ADR-0013-enabled,
  ADR-0009-gated) for the list/GC tax.
- A future DREAM JIT, when it lands, will be BeamAsm-shaped and will
  contribute the same ~2x -- it is an *amplifier* on an already-narrow
  interpreter, not a substitute for fixing the representation.

**The honesty note the roadmap needs** (added to `02-roadmap.md` and
`performance-bar.md`): "comparable-or-better than C BEAM" means **vs
BeamAsm-enabled C BEAM** (the harness oracle is the default JIT build).
The path to the bar is the **interpreter** (narrow `Term` + dispatch +
multi-scheduler); JIT Tier 2 is a contingent amplifier, not the
mechanism. The 1.5x bar is **plausible on fib/ring/gen_server via the
interpreter path** (the dispatch wins + N3 attack the measured cause and
are already trending the right way). It is **most at risk on sieve**
(~1513x), which needs the GC/allocation substrate (C4 arena), not the
JIT. If, after the full substrate program + re-measurement, a workload
class still misses 1.5x and the residual is dispatch-attributable, Tier
2 triggers; if the residual is GC/scheduling/message-passing, the bar
is met (or missed) by substrate levers the JIT does not touch. No
evidence supports the proposition that v0.6 needs an optimizing JIT to
reach the bar; the evidence (BeamAsm is a ~2x template JIT, DREAM's gap
is a representation cost) says the opposite.

No number change to the 1.5x bar is warranted now: it is the right
target, it is measured, and the interpreter path is trending toward it.
The change is the framing note above, so a future reader does not
mistake "comparable to C BEAM" for "must match an optimizing JIT" or
conclude the bar requires Tier 2.

## Consequences

- `dreamvm-jit-cranelift` and `dreamvm-types` stay `grow*` (CONTINGENT)
  in the roadmap table -- unchanged classification, now with a formal
  ADR behind the contingency instead of scattered crate-doc notes.
- The JIT *correctness* items remain v0.6-IN regardless of this DEFER:
  JIT reduction accounting (anti-spin) and `BifReturn::Trap` shim
  correctness. This ADR governs the *perf* contingency only.
- The substrate program (ADR 0013, ADR 0014, A-series) is the v0.6 perf
  critical path. The release-readiness walk re-measures
  `perf-throughput.sh` under the multi-scheduler daemon before any
  Tier 2 adjudication.
- A future revival of Tier 2 work needs only the trigger above firing on
  re-measured data -- no new ADR, because this ADR pre-specifies the
  trigger and the Tier 2 definition. (An *optimizing* JIT beyond the
  BeamAsm-shaped Tier 2 defined here would need its own ADR.)
- `dreamvm-types` continues to exist as the lattice the contingent Tier
  2 would consume. It is not retired by this DEFER; the backlog's
  "move dreamvm-types to a tier2-prep branch" suggestion is a separate
  workspace-hygiene call, not decided here.

## Alternatives considered

### A. GO -- land Tier 2 in v0.6 alongside the substrate work

Rejected. It optimizes on top of the boxed `Term` the measurements
identify as the root cause; the specialised native paths and JIT shims
would still pay the 56-byte clone/drop, so Tier 2 over the wide `Term`
banks a fraction of its potential and would have to be substantially
re-cut after N3. It also spends scarce substrate-session effort on the
wrong layer while fib/ring/sieve/gen_server FAIL for a reason Tier 2
does not address. BeamAsm's own ~2x ceiling shows a template JIT cannot
close DREAM's 17x-1500x gap regardless of when it lands.

### B. Out-of-domain cut -- DREAM is interpreter-only, no JIT in v0.6+

Rejected. JIT is in-domain (ships at v0.4; the roadmap names Tier 2; a
production BEAM-parity VM plausibly wants the same ~2x BeamAsm-class
amplifier C BEAM has). The right classification is DEFER with a measured
trigger, not a permanent scope cut.

### C. Revise the 1.5x bar to "within Nx of BeamAsm"

Rejected as premature. The bar is correct and measured; the interpreter
path is trending toward it (A1+A2 already halved the fib gap). Loosening
the bar before the substrate program is even complete would be giving up
on a target the evidence says is reachable. The honesty note (the bar is
vs BeamAsm-C-BEAM, reached via the interpreter) is the right adjustment;
a looser number is not. Revisit only if, after the full substrate
program + re-measurement, a workload class provably cannot reach 1.5x by
any in-scope lever -- which the current evidence does not show.

## Cross-references

- ADR 0013 (narrow `Term`) -- the substrate change that attacks the
  measured root cause; N3 is the gate this DEFER sequences behind.
- ADR 0014 (multi-scheduler) -- the other substrate lever the bar waits
  on; re-measurement runs under it.
- ADR 0009 (feature-gated unsafe) -- governs C4 arena cons cells (the
  sieve lever), still behind `dreamvm-gc/unsafe-arena`.
- `docs/stewardship/performance-bar.md` -- the bar; gets the honesty
  note.
- `docs/crates/dreamvm-jit-cranelift.md`, `dreamvm-types.md` -- the Tier
  2 design hooks (`JitFrame::fcalls`, Y->X pre-materialisation, the
  lattice consumer).
- `docs/process/perf-throughput-2026-06-12.md`,
  `substrate-progress-2026-06-12.md` -- the measured gap.
- `~/github/erlang/otp/erts/emulator/internal_doc/BeamAsm.md` -- the
  primary evidence that BeamAsm is a ~2x template JIT, not an optimizing
  compiler.
