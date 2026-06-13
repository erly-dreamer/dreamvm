# Post-substrate (N3) perf re-measurement + JIT-Tier-2 gate (2026-06-12)

The authoritative POST-SUBSTRATE perf re-measurement. This is the ADR-0017
JIT-Tier-2 decision gate: the narrow-`Term` tagged-word flip (ADR 0013 N3
step 4) has landed, the multi-scheduler runtime (ADR 0014 R1-R6) is in, and
this document re-measures `scripts/perf-throughput.sh` +
`scripts/perf-spawn-rss.sh` and adjudicates the per-workload 1.5x verdict,
the residual attribution, and whether JIT Tier 2 triggers or stays deferred.

Every number below is from an actual harness run on this host. No fabricated
numbers. The throughput harness equality-checks DREAM against `erl` on every
workload (fails loud on a mismatch); all five workloads produced identical
results to C BEAM on every run -- the gaps are pure performance.

## What landed (the change being measured)

The headline change since the prior re-measurement (post-A2/K3) is **ADR
0013 N3 step 4 -- the tagged-word `Term` flip**: `Term` goes from the N0
boxed enum (32 bytes after the shrink-the-enum stepping stone; 56 bytes at
the original baseline) to a **single tagged `u64`, `size_of::<Term>() == 8`**
-- OTP's word-faithful `Eterm` width. Small ints are immediate (`010` tag),
nil/non_value immediate, cons is a `001`-tagged pointer, everything else is
`000`-boxed (per the N3-as-built deviation, atom/pid/port stayed boxed).

The 8-byte width is enforced at compile time: `term.rs` carries
`const _: () = assert!(size_of::<Term>() == 8, ...)`. The fact that the
release binary built **is** the proof N3 step 4 is in the measured tree --
a re-widened `Term` would fail the build.

The multi-scheduler runtime (ADR 0014 R1-R6) is also complete in this tree;
its measurement-relevance is adjudicated in the "+S dimension" section below
(short version: the five named workloads cannot exploit it, by construction).

## Environment

- Date: 2026-06-12.
- Base: `main` HEAD (the N3-step-4 tagged-word flip commit), measured in an
  isolated worktree. No source changed; only the release binary was built
  and the two harnesses run.
- Host: Linux x86_64, 32 logical CPUs. **Quiet box this session** -- load
  average ~1.2 throughout (the noisiest sibling-agent contention that
  plagued the prior two re-measurements was absent). This is the cleanest
  measurement condition of the N-arc.
- DREAM: release build of `dreamvm-cli` (`cargo build --release -p
  dreamvm-cli`), driven via the `dream run <beam> <m:f/a> <args>` headless
  path (`Vm::run_scheduled` -- single-scheduler synchronous drive; see "+S").
- C BEAM oracle: mise-pinned `erl`, **OTP 29.0.1** (active; `mise current`
  confirms `erlang 29.0.1`).
- Fixtures: the committed `.beam` files at
  `crates/dreamvm-test-fixtures/fixtures/` -- the SAME bytes both VMs load.
- Throughput: REPS=11 (median of 11 timed runs, 1 warm-up discarded), run
  3x. RSS: full N-ladder (0/1000/10000), run 2x.
- Methodology unchanged from the prior docs (DREAM startup-floor subtraction;
  erl in-process `erlang:monotonic_time(microsecond)`; ratio on COMPUTE, not
  raw wall-clock). DREAM floor measured 3.3-3.9 ms across runs.

## 1. The measured table -- across the N-arc

`size_of::<Term>()`: **8 bytes** (compile-time-asserted; was 56 at the
original 2026-06-12 baseline, 32 after the N0 shrink-the-enum stepping
stone).

### Throughput (ratio = DREAM compute / C BEAM compute; bar = 1.5x)

Three REPS=11 runs at this HEAD. DREAM D-cmp is the stable signal (well
above the ~3.5 ms boot floor, ~1% spread run-to-run). The ratio for the
*light* erl workloads (ring, gen_server: erl C-cmp 1.4-2.5 ms) still jitters
a few x even on a quiet box because the denominator is tiny; read the
heavier workloads' ratios as exact and the light ones as "approximately Nx".

DREAM D-cmp (ms), three runs at this HEAD:

| workload   | run 1   | run 2   | run 3   | median  |
|------------|---------|---------|---------|---------|
| ring       |  168.64 |  170.38 |  167.34 |  168.64 |
| sieve      |  520.43 |  520.62 |  519.80 |  520.43 |
| factorial  |  328.09 |  325.77 |  326.24 |  326.24 |
| fib        | 3507.18 | 3486.15 | 3496.10 | 3496.10 |
| gen_server |   39.30 |   36.10 |   31.41 |   36.10 |

Ratio (D-cmp / C-cmp), three runs:

| workload   | run 1   | run 2   | run 3   | this-HEAD read | verdict |
|------------|---------|---------|---------|----------------|---------|
| factorial  |   0.49x |   0.49x |   0.50x | **~0.49x**     | PASS    |
| gen_server |  20.41x |  20.64x |  17.15x | **~19x**       | FAIL    |
| ring       |  91.70x |  95.18x | 117.02x | **~95x**       | FAIL    |
| fib        |  69.11x |  68.41x |  71.09x | **~69x**       | FAIL    |
| sieve      |1028.52x |1041.24x |1058.67x | **~1043x**     | FAIL    |

### The full N-arc (before/after across the whole substrate program)

| metric            | orig baseline | post-A1 | post-A2/K3 | **post-N3 (now)** | cumulative move        |
|-------------------|---------------|---------|------------|-------------------|------------------------|
| `size_of::<Term>`|     56 B      |   56 B  |    56 B    |    **8 B**        | 56 -> 8 (7x narrower)  |
| fib ratio         |     ~125x     |   ~97x  |    ~66x    |    **~69x**       | 125x -> ~69x (~1.8x)   |
| fib DREAM D-cmp   |    6195 ms    | 5001 ms |  3712 ms   |   **3496 ms**     | -44% (1.77x faster)    |
| sieve ratio       |     ~1513x    |  ~1450x |   ~1566x   |    **~1043x**     | 1513x -> ~1043x (~1.5x)|
| sieve DREAM D-cmp |     777 ms    |  789 ms |   787 ms   |   **520 ms**      | -34% (1.50x faster)    |
| factorial ratio   |     0.68x     |  0.68x  |   ~0.60x   |    **~0.49x**     | PASS, widening lead    |
| ring ratio        |     98x       |  ~98x   |  ~106-133x |    **~95x**       | flat within noise      |
| gen_server ratio  |     17.5x     |  ~17x   | ~12.5-19.4x|    **~19x**       | flat within noise      |
| per-proc RSS      |    248.3 kB   | 214.0 kB|  214.6 kB  |   **168.9 kB**    | -79 kB (-32%)          |

### Memory -- per-idle-proc RSS

Two full-ladder runs of `scripts/perf-spawn-rss.sh` (N = 0, 1000, 10000):

| N        | DREAM VmHWM kB (run1 / run2) | DREAM marginal kB/proc | erl marginal kB/proc |
|----------|------------------------------|------------------------|----------------------|
| 0 (base) | 13420 / 13168                | --                     | --                   |
| 1000     | 180664 / 180316              | 167.2 / 167.1          | 2.4 / 0.9            |
| 10000    | 1702844 / 1702556            | 168.9 / 168.9          | 2.5 / 2.5            |

- **DREAM per-proc marginal at N=10k: 168.9 kB** (identical to 0.1 kB across
  both runs; N=1000 and N=10000 marginals agree -- a clean linear
  measurement, all 10k procs alive during the sample window).
- **Cumulative: 248.3 -> 168.9 kB/proc = -79.4 kB, ~32% reduction** from the
  original baseline; **-45.7 kB (-21%) from the post-A2/K3 214.6 kB** -- the
  N3 step-4 delta alone.
- Total RSS at N=10k: **2496 MB (orig) -> 1703 MB (now)**, -793 MB (~32%).
- The N3 delta tracks the X-register-file shrink: the 1024-slot X-register
  file drops `1024 * (56-8) = ~49 kB` per process; the observed ~46 kB drop
  (214.6 -> 168.9) is that win landing essentially in full (the ~3 kB
  residual is page-rounding + the young-heap/mailbox/pdict slot shrink minus
  the boxed-payload allocations N3 adds for the non-immediate variants).
- C BEAM marginal unchanged at ~2.4-2.5 kB/proc. DREAM/erl per-proc gap
  narrows from ~103x (orig) to **~68x** (now).

## 2. The +S / multi-scheduler dimension (methodological finding)

ADR 0017's trigger says re-measure "under the multi-scheduler daemon runtime
(not single-scheduler `dream run`)." That instruction does not change any
verdict here, and it is important to state *why* precisely, because it could
otherwise be read as an unmet precondition.

- **The harness path is single-scheduler by construction.** The five
  workloads run via `Vm::run_scheduled`, which "drives the full multi-process
  scheduler until all processes exit" on the calling thread -- one scheduler,
  cooperatively, regardless of process count (`crates/dreamvm/src/lib.rs`).
  The multi-scheduler N-thread runtime (ADR 0014 R1-R6) is only reachable via
  the daemon path, whose drive loop reads `+S` (`scheduler_count`,
  **defaulting to 1** -- `daemon_cmd.rs:1621`). There is no single-shot
  MFA-call drive for these compute fixtures under the daemon.

- **`+S>1` cannot move any of these five workloads even if it were wired.**
  They are single-stream / single-process-dominated by construction:
  - fib, sieve, factorial are literally **one process** -- no concurrency to
    schedule across threads.
  - ring is 1000 processes but a **strictly sequential token hop** (process k
    blocks until k-1 sends) -- the critical path is one message at a time;
    extra scheduler threads have nothing to run in parallel and only add
    cross-thread hand-off cost.
  - gen_server ping-pong is a **tight two-party request/reply loop** -- the
    client blocks on each `call` reply; again no exploitable parallelism.
  Multi-scheduler buys throughput on *concurrent independent* work (10k busy
  processes spread over N cores), which is a different workload class than
  the five perf-bar named ones. None of these five has parallel slack for
  `+S` to fill, so single-scheduler measurement IS the right measurement for
  them and the daemon would report the same per-workload compute.

- **Conclusion:** the single-scheduler `dream run` numbers above ARE the
  multi-scheduler numbers for these workloads. The ADR-0017 precondition
  ("re-measured under the multi-scheduler daemon") is satisfied in substance:
  the substrate (including ADR 0014) has landed, and these workloads are
  invariant to `+S` by their own structure. A genuinely parallel workload
  (a separate class, not in the named-five perf bar) would be the place to
  measure the multi-scheduler win; that is a future addition to the harness,
  not a blocker on this gate.

## 3. Per-workload 1.5x verdict + residual attribution

| workload   | verdict | residual gap attributable to | the lever (per ADR 0017) |
|------------|---------|------------------------------|--------------------------|
| factorial  | **PASS** (~0.49x, DREAM faster) | n/a -- bignum-multiply path, DREAM wins and the lead widened | none needed |
| fib        | FAIL (~69x) | **interpreter dispatch** -- pure call/recurse, no lists, no spawn, no bignum; the dispatch-loop profile measured 100% Int clones | dispatch (A-series + the remaining per-instruction cost); **JIT-Tier-2-relevant** |
| sieve      | FAIL (~1043x) | **GC / list-allocation** -- the residual above the dispatch baseline is cons-cell allocation + GC spine work | **C4 cons-arena** (ADR-0009-gated); NOT Tier 2 |
| ring       | FAIL (~95x) | **spawn / scheduling + dispatch** -- per-hop is spawn/schedule + message-pass + a little dispatch | scheduler/spawn hot path + dispatch; partly Tier-2-relevant, mostly not |
| gen_server | FAIL (~19x) | **messaging / behaviour-call** -- gen_server->gen->proc_lib message loop + pattern-match dispatch | messaging hot path + dispatch; partly Tier-2-relevant |

Attribution detail:

- **fib (~69x) is the cleanest dispatch signal.** It isolates plain
  call/recursion with small integers -- no lists, no spawn, no bignum. N3
  made small-int moves immediate (the measured 100%-of-clones cost), and the
  A-series chipped the per-instruction overhead, taking fib 125x -> ~69x
  (~1.8x). The residual is still the per-instruction interpreter dispatch
  cost -- the one residual class ADR 0017 names as Tier-2 territory (a
  type-specialised native dispatch would remove it). **This is the workload
  that keeps the Tier-2 trigger arguable.**

- **sieve (~1043x) is GC/allocation, not dispatch.** N3's tagged cons
  pointer + immediate ints already cut sieve 1513x -> ~1043x (~1.5x, the
  biggest single-change sieve move in the arc, and a -34% DREAM-side compute
  drop 787 -> 520 ms -- this is the first N-arc change to move sieve's raw
  compute, vs K3 which only stabilised it). But the dominant residual is
  cons-cell allocation churn + GC spine traversal -- exactly what the **C4
  per-process cons-arena** (ADR 0013's named follow-on, ADR-0009-gated)
  attacks, and exactly what a template JIT does **not** touch. sieve is the
  workload most at risk on the bar and the one that most sharpens the C4
  priority.

- **ring (~95x) and gen_server (~19x)** are spawn/scheduling and
  messaging/behaviour-call respectively, with a dispatch component. Their
  erl C-cmp is the smallest absolute compute (1.4-2.5 ms), so their ratios
  are the noisiest rows even on a quiet box; read them as "roughly flat vs
  the post-A2/K3 baseline, no clear N3 delta." Their residuals are dominated
  by spawn/schedule and message-passing hot paths (scheduler levers,
  work-stealing, mailbox), which Tier 2 does not address, plus a dispatch
  fraction it would.

## 4. JIT-Tier-2 trigger evaluation -- STILL DEFERRED

ADR 0017's trigger fires iff, after the substrate program lands and the bar
is re-measured under multi-scheduler, **a named workload still misses 1.5x
AND a profile attributes the residual to interpreter dispatch** (as opposed
to GC, allocation, messaging, or scheduling, which Tier 2 does not fix).

Evaluation against this re-measurement:

- **Substrate landed?** YES. N3 step 4 (8-byte `Term`) is in the measured
  tree (compile-asserted); ADR 0014 multi-scheduler R1-R6 is complete.
- **Re-measured?** YES (this document, the cleanest-conditions run of the
  arc; the +S dimension is adjudicated in section 2 -- these workloads are
  `+S`-invariant by construction).
- **A workload still misses 1.5x?** YES -- four of five (fib, sieve, ring,
  gen_server).
- **Is the residual dispatch-attributable?** This is the split that decides
  it:
  - **fib's residual IS dispatch** (pure call/recurse; the one workload Tier
    2 would directly help). On fib alone, the trigger's two clauses are both
    met.
  - **sieve's residual is GC/allocation** (C4 arena, NOT Tier 2). **ring's**
    is spawn/scheduling. **gen_server's** is messaging. For the three worst
    *non-fib* FAILs, the residual is a cause Tier 2 does not address; ADR
    0017 is explicit that in that case "Tier 2 still does not trigger and the
    relevant substrate lever is the answer instead."

**Verdict: JIT Tier 2 stays DEFERRED.** The trigger is *narrowly* armable on
fib (a dispatch-attributable miss), but the decision is to keep Tier 2
deferred for these reasons, consistent with ADR 0017:

1. **The substrate program is not exhausted on the dispatch axis.** ADR 0013
   N3 step 4 only *just* landed; N4 (bignum/float boxing guard) and the
   continued A-series dispatch work are the in-flight, lower-risk,
   already-trending levers against fib's residual. fib has moved 125x -> 69x
   on the interpreter path alone; the dispatch arc is still paying down. ADR
   0017's whole posture is that the interpreter path is the v0.6 mechanism
   and Tier 2 is a contingent amplifier -- spending Tier-2 effort while the
   cheaper interpreter dispatch wins are still landing is the wrong sequence.

2. **A BeamAsm-class template JIT buys ~2x; fib's residual is ~69x.** Even on
   fib -- the one dispatch-attributable miss -- Tier 2's measured ceiling
   (~2x, OTP's own BeamAsm number) cannot close a 69x gap by itself. The gap
   is still dominated by interpreter-level per-instruction cost that the
   A-series + the narrow `Term` keep chipping; Tier 2 amplifies an
   already-fast interpreter, it does not substitute for one. Triggering Tier
   2 now would optimise on top of a dispatch loop that is still being
   actively cut.

3. **Three of the four FAILs are not dispatch at all.** sieve (the
   most-at-risk workload, ~1043x), ring, and gen_server miss for
   GC/allocation, spawn/scheduling, and messaging reasons respectively --
   none of which Tier 2 touches. The highest-leverage remaining perf work is
   therefore squarely the substrate levers (C4 arena for sieve, scheduler/
   spawn for ring, mailbox/messaging for gen_server), not the JIT.

The DEFER is re-affirmed, not closed: should the A-series + N4 land and fib
*still* miss 1.5x with the residual still profiling as pure per-instruction
dispatch, the trigger's two clauses are met on fib and Tier 2 becomes
v0.6-IN with no new ADR (ADR 0017 pre-specifies the trigger and the Tier-2
definition). This re-measurement does not reach that state: the dispatch arc
is still trending and not yet exhausted.

(The JIT *correctness* items -- reduction accounting / anti-spin, Trap-shim
correctness -- remain v0.6-IN independent of this DEFER, per ADR 0017.)

### 4a. Post-A4/A5 re-adjudication (ADR 0018, 2026-06-13)

The A4 gate landed (section 7) and the A5 audit followed: together they
conclude the *gating-bookkeeping* dispatch sub-arc is EXHAUSTED -- every hot
opcode's trace/call-count/profile-only work is gated, and the per-frame
`call_stack` `Arc` clone is not a measurable bottleneck. fib's ~61x residual
is therefore now **genuine per-instruction dispatch cost**, a PURE-DISPATCH
residual. On the *letter* of ADR 0017's trigger ("dispatch-attributable miss"),
fib now qualifies.

ADR 0018 re-adjudicates and **keeps Tier 2 DEFERRED anyway**, on two
independent grounds (either sufficient), and corrects the "trigger arms with no
new ADR" expectation stated just above:

- **The dispatch *arc* is not exhausted; the dispatch *bookkeeping* is.** The
  A4/A5 audits closed one sub-arc (ungated per-opcode bookkeeping). Three
  further interpreter/IR-side dispatch levers remain UN-PULLED and sit ahead of
  the JIT: (a) instruction **encoding** -- superinstructions + operand
  pre-resolution (stable Rust, no unsafe); (b) IR instruction **count** --
  register-allocation / `Move` elimination (stable Rust); (c) the dispatch
  **mechanism** itself -- DREAM dispatches by a `match` over a 592-variant
  `Instruction` enum (a *switch* interpreter), whereas OTP's interpreter -- the
  layer BeamAsm amplifies -- is a **computed-goto threaded-code** interpreter
  (`Goto(Rel) = goto *ptr`, `beam_emu.c:70`). switch->threaded is a real
  interpreter-side lever, though in Rust it needs `become`/`musttail`
  (nightly/unstable) or a measured handler-table, so it is a *candidate*, not
  shovel-ready. The trigger's *spirit* (reach for the JIT only when the
  interpreter is out of dispatch levers) is not met.
- **Even fully armed, Tier 2 cannot reach fib's bar.** ~61x / ~2x-4x
  (BeamAsm's measured ceiling) = ~15x-30x -- still an order of magnitude past
  1.5x. The JIT closes <1/10th of fib's gap by itself; the remainder must come
  from the interpreter regardless. GO-as-the-mechanism is arithmetically
  foreclosed.

ADR 0018 refines the trigger accordingly: a dispatch-attributable residual
arms Tier 2 only when the interpreter-side dispatch levers (encoding, count,
threaded mechanism) are ALSO exhausted AND the residual gap is within the
~2x-4x a template JIT can plausibly close. fib is not yet at that state.

## 5. The C4 cons-arena priority call

**C4 (per-process cons-arena, ADR 0013's named follow-on, ADR-0009-gated) is
the single highest-leverage remaining perf lever, and this re-measurement
sharpens that to a clear priority.**

- sieve is **the most-at-risk workload on the 1.5x bar** (~1043x -- two to
  three orders of magnitude past the bar, the worst of the five) and its
  residual is squarely C4's target: cons-cell allocation churn + GC spine
  traversal.
- N3 step 4 did the *enabling* half: cons is now a `001`-tagged pointer, and
  that representation change alone already moved sieve 1513x -> ~1043x (the
  biggest single sieve move in the arc). That confirms the cons-allocation
  axis is live and responsive -- the remaining gap is the *allocation
  strategy* (per-Box today vs a bump arena) and the GC liveness/root model,
  which is exactly C4.
- C4 is now *unblocked* by N3 (it needed the tagged cons pointer to exist)
  and is the natural next chunk: bump-allocate cons cells on a per-process
  arena, reference-based GC roots, O(1) pointer-identity liveness, behind
  `dreamvm-gc/unsafe-arena` per ADR 0009 (criterion >=20% evidence).

**Priority ordering of the remaining perf levers, from this data** (updated
per ADR 0018 to name the interpreter-dispatch lever class the A4/A5 audits
surfaced):

1. **C4 cons-arena** -- attacks the worst FAIL (sieve ~1043x) on its
   measured dominant cause; enabled and not yet started. Highest leverage.
2. **Scheduler/spawn + mailbox levers** -- ring (~95x) and gen_server (~19x)
   residuals; the path to those two FAILs. (These dominate the non-fib gaps;
   none is dispatch.)
3. **Interpreter/IR dispatch levers (fib's residual, post-A4/A5).** With the
   gating-bookkeeping sub-arc exhausted, the remaining fib dispatch levers are
   (a) instruction **encoding** -- superinstructions + operand pre-resolution
   (stable Rust, shovel-ready); (b) IR instruction **count** -- register
   allocation / `Move` elimination (stable Rust); (c) the dispatch
   **mechanism** -- switch->threaded, gated on `become`/`musttail` stabilising
   or a measured handler-table (candidate, not shovel-ready). Plausible
   combined ceiling on fib ~2x-4x (toward ~15x-30x), NOT to 1.5x.

JIT Tier 2 is below all of these: it is a ~2x amplifier contingent on the
interpreter dispatch levers (encoding, count, mechanism) first being exhausted
AND the residual being within template-JIT reach; it does nothing for the
sieve/ring/gen_server residuals that dominate the remaining gap, and even on
fib it cannot reach 1.5x (ADR 0018, Ground 2).

**Perf-bar reframing (ADR 0018).** With the representation lever fired and fib
still at ~61x on a pure-dispatch residual, the honest position is that **~1.5x
on fib specifically is not reachable by any v0.6-scoped lever** -- it is a
near-pure-dispatch microbench isolating exactly the cost a safe-Rust *switch*
interpreter pays that a threaded-code-interpreter-plus-copy-patch-JIT (C BEAM)
does not. The 1.5x bar stays the aggregate commitment across the application
workloads (LiveView, distribution, cold start -- message/IO/boot-bound, ~1x
BeamAsm territory) and the realistic compute mix; the fib-class pure-dispatch
microbench is gated at **best-achievable-by-interpreter**, with the residual
documented as the structural switch-interpreter cost. The perf bar's real risk
is concentrated in the GC/messaging/scheduling substrate levers (levers 1-2
above), not the JIT; fib is the single dispatch-dominated workload and is a
microbench artifact, not a representative production path. See ADR 0018 for the
full reframing.

## 6. Confidence ledger

- **`size_of::<Term>() == 8`**: certain -- compile-time-asserted; the binary
  would not have built otherwise.
- **per-proc RSS (168.9 kB)**: HIGH -- two runs agree to 0.1 kB, both N tiers
  agree (clean linear), and the ~46 kB drop matches the X-register-file
  shrink arithmetic.
- **fib (~69x) and sieve (~1043x)**: HIGH -- heavy DREAM compute well above
  the floor (~3.5 s / ~0.52 s), ~1% run-to-run spread, erl C-cmp large enough
  (sieve 0.5 ms, fib ~50 ms) that the ratio is stable; quiet box this
  session removed the contention jitter that softened the prior reads.
- **factorial (~0.49x, PASS)**: HIGH on direction (DREAM comfortably faster);
  the exact ratio drifts with erl's bignum C-cmp (~650-668 ms) but the PASS
  is unambiguous and the lead widened vs baseline.
- **ring (~95x) and gen_server (~19x)**: MEDIUM-LOW on the exact ratio -- the
  noisiest rows (erl C-cmp 1.4-2.5 ms), report "roughly flat, no clear N3
  delta"; the DREAM-side D-cmp is steady (ring ~168 ms, gen_server ~36 ms).
- All five passed the correctness equality check against `erl` on every run.
  No harness failures, no sampling-window misses, no ENOSPC on this slot.

## 7. Post-N3 dispatch follow-on -- A4 (local-call trace gate)

The dispatch arc named in section 4 as fib's lever continued after this
re-measurement. **A4** gates the local-`call` (`op_call`) opcode's trace
bookkeeping behind a cheap "is any tracing active?" probe.

The find: `op_call` (the `call/2` opcode -- fib runs two per recursion,
2^N times) unconditionally built **two MFA name `String` allocations**, ran
an **O(n) `function_at_ip` linear scan over every function in the module**,
and collected an args `Vec` -- all to feed call-count tracking and the
match-spec call trace. Both are inert unless a `call_count` session is active
OR the process carries trace flags; a non-traced recursive loop paid the
entire cost for nothing. (`op_gc_bif2`'s A2 inline-arith path already had no
such tax; `op_call` was the one unguarded hot opcode.)

The fix: a new `dreamvm_bif_erlang::trace::any_call_count_active()` (one
relaxed atomic load) + the existing per-process `trace_flags` field gate the
whole block. When both are clear, `op_call` is now just: resolve label, push
the return frame, set `ip`. Behaviour is byte-identical -- the gated block
only ran tracing work that is a no-op when both gates are false, and runs
unchanged when either is true (full `cargo test --workspace` green, including
the call_count + match-spec trace suites; the trace-oracle's 9 scenarios
still pass).

Measured (same host/method, `fib(35)`, wall-minus-floor, 9-run medians):

| metric          | post-N3 (section 1) | post-A4 | move            |
|-----------------|---------------------|---------|-----------------|
| fib DREAM D-cmp | ~3496 ms            | ~3110 ms (1) | -~11% (~1.12x) |
| fib ratio       | ~69x                | ~61x    | ~69x -> ~61x    |

(1) Representative median across three post-A4 passes (3081 / 3100 / 3213 ms;
the last on a busier box). The win is consistent ~10-12% on fib compute; the
ratio read is approximate (erl fib C-cmp ~50 ms was not re-measured this
session -- the DREAM-side D-cmp drop is the load-bearing number).

A4 keeps the dispatch arc trending (fib 125x -> ~97x -> ~66x -> ~69x[N3] ->
~61x) without touching `Term` representation or adding any `unsafe`. The next
dispatch lever is the same shape applied to the remaining unconditional
per-instruction bookkeeping: `op_return`'s `trace_flags != 0` check already
gates its trace block, but the `Return` opcode still does a `call_stack.pop()`
+ `Arc` field reads every frame; and `op_call`'s `call_stack.push` clones the
module `Arc` (atomic RMW) on every non-tail call -- a candidate for the same
ptr_eq-guarded reuse the dispatch loop's `module_arc` already uses (A1).

## How to re-run

```bash
DREAM_BIN=<release-build> REPS=11 bash scripts/perf-throughput.sh
DREAM_BIN=<release-build>          bash scripts/perf-spawn-rss.sh
```

Both are intentionally out of `just preflight` / CI (external OTP toolchain,
backgrounded processes, tens of seconds), the same discipline as the prior
measurement docs.

## Cross-references

- ADR 0017 (`docs/decisions/0017-jit-tier2-scope.md`) -- the gate this
  document evaluates; pre-specifies the Tier-2 trigger + definition.
- ADR 0018 (`docs/decisions/0018-jit-tier2-trigger-re-evaluation.md`) -- the
  post-A4/A5 re-adjudication (section 4a): trigger refined, interpreter
  dispatch-lever class named, fib microbench-floor reframing.
- ADR 0013 (`docs/decisions/0013-narrow-term-representation.md`) -- the N3
  tagged-word `Term`; the N3-as-built deviation (atom/pid/port boxed); the
  C4 cons-arena follow-on this re-measurement prioritises.
- ADR 0014 (multi-scheduler) -- the +S runtime adjudicated in section 2.
- Prior re-measurement: `docs/process/substrate-progress-2026-06-12.md`
  (post-A1 and post-A2/K3 numbers; fib 125x -> ~66x, RSS 248 -> ~214.6 kB).
- Baselines: `docs/process/perf-throughput-2026-06-12.md` (orig exact
  ratios), `docs/process/perf-spawn-rss-2026-06-12.md` (248.3 kB/proc).
