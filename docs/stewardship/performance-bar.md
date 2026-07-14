# Performance bar

What DREAM commits to on performance, what it doesn't, and how
performance claims get measured rather than asserted.

> **v0.7 update (2026-06-30).** v0.6 shipped with perf as a REPORT, not a gate.
> For v0.7 the "within 1.5x of C BEAM" bar below is SUPERSEDED by **ADR 0023:
> parity-or-better -- as fast as C BEAM, or as fast as safe Rust gets, with
> unsafe wins behind feature gates**. The v0.7 program (goal, meter, experiments)
> lives in `docs/perf/`. Two things in the body below are now historical: the
> narrow-`Term` flip has SHIPPED (so the "17x-1500x gap is the boxed-`Term`
> representation cost" framing is dated -- the residual is interpreter dispatch +
> the boxed *interiors*, see `docs/design/term-build-arena.md`), and the JIT is no
> longer "a ~2x amplifier we defer" but the v0.7 dispatch keystone (its
> narrow-`Term` precondition is met). The BEAM-relative measurement discipline
> below still holds.

## The bar is BEAM-relative

DREAM is positioned as a Rust BEAM-compatible VM. Performance
comparisons are against the C BEAM running the same `.beam` files
on the same hardware, not against an absolute number. The pinned
OTP version (per `mise.toml`, currently OTP 29.0.1) is the oracle.

**The oracle is BeamAsm-enabled C BEAM** (the default JIT build is
what `scripts/perf-throughput.sh` runs). This matters for how the bar
is reached: BeamAsm is a load-time template/copy-patch JIT, not an
optimizing compiler -- it buys C BEAM only ~2x over the OTP interpreter
on average (up to ~4x compute-bound, ~1x message-bound; OTP's own
figure, `~/github/erlang/otp/.../internal_doc/BeamAsm.md`). DREAM's
current gap to that oracle is 17x-1500x, two-plus orders of magnitude
larger than anything a template JIT contributes, because the gap is a
boxed-`Term` *representation* cost, not dispatch-template overhead. So
the path to the bar is DREAM's **interpreter** (narrow `Term` ADR 0013
+ dispatch wins + multi-scheduler ADR 0014); a DREAM JIT, when it lands,
is a BeamAsm-shaped ~2x amplifier on an already-narrow interpreter, not
the mechanism that reaches the bar. See ADR 0017.

## v0.6 is the production-grade gate

v0.1-v0.5 shipped. They cleared the milestone bars they declared
for themselves (factorial within ~10x, Phoenix cluster acceptance
end-to-end). v0.5 measured a baseline (~1030ms cold start; no
throughput measurement yet) and explicitly re-baselined the
production-grade perf bars to v0.6.

**The v0.6 perf bar is PERCEPTIBLE LATENCY on real interactions, not a
throughput ratio (ADR 0020, refining 0019).** v0.6 is the "give it a try,
it should feel basically the same" milestone; "feels the same" is a latency
claim, not a throughput-ratio claim. The bar: the p99 of real
request/message round-trips stays in the same order of magnitude as C BEAM
and below human-perception thresholds, measured on the Application-latency realistic-
application rig. Four workload classes are still measured against C BEAM on
the pinned OTP, and the bar is **per-workload-class** (ADR 0019): the
realistic-application aggregate is the commitment, while the
dispatch-dominated proxies (fib + message-saturation + sieve + ring) are
DEMOTED from gates to tracked DIAGNOSTICS -- the oracle is BeamAsm-JIT and a
safe-Rust switch interpreter cannot reach 1.5x against a JIT on pure-dispatch
work. The structural deviation is documented loud, never hidden behind a
softened number. The literal benchmark-closing (the type-specializing JIT)
is v0.7.

**The fidelity / perf line (ADR 0020).** A scheduling / ordering /
latency-CORRECTNESS gap is v0.6 FIDELITY (it violates "feels the same"
regardless of throughput -- the newly-spawned-process starvation tail,
mailbox ordering, monitor/signal timing, GC-pause latency spikes). A
throughput RATIO is v0.7 perf. The standing differential-parity sweep is
the v0.6 critical path; perf numbers are a REPORT for v0.6, not a gate.

**The aggregate application rig (Application-latency, ADR 0019/0020).** The v0.6 perf
commitment is measured on a realistic mixed-workload Phoenix/OTP app
(compute + IO + messaging + GC) under parallel load on a quiesced host,
measured against OTP 29.0.1 BeamAsm with per-workload attribution
(portable in-VM scheduler/GC/reduction counters; OS flamegraph where the
host permits). Per ADR 0020 it confirms **no perceptible-latency regression
on real interactions** -- a REPORT, with a hard anti-cliff only on the
real-application classes (the synthetic dispatch proxies are diagnostics);
what makes v0.6 ship is the OTP-parity backlog emptying. It has not yet been
run; standing
up the rig is the owed step (its functional prerequisites -- the
Phoenix.Tracker map-comp crash and the multi-scheduler N>1 WS-serving
defect -- are fixed). The dispatch-isolating synthetic proxies
(saturation, fan-out) are diagnostic, not the gate.

### Workload class 1 -- Phoenix LiveView under load

The headline application workload. Drives the acceptance app
(`acceptance/phoenix_app/`) under sustained traffic:

- Concurrent HTTP/WS sessions (target: matches C BEAM's session
  count per node within 1.5x at saturation).
- Cross-node Presence churn (joins / leaves / heartbeats; target:
  matches OTP within 1.5x latency).
- Cross-node PubSub broadcast throughput (target: matches OTP
  within 1.5x messages per second).
- Rolling reload mid-traffic with no dropped sessions (correctness
  + latency variance; target: matches OTP).

### Workload class 2 -- compute-bound microbenchmarks

The reproducible synthetic benchmarks:

- `ring` (process spawn + send + exit; ring of N processes
  forwarding a token).
- `fibonacci` / `factorial` (function-call hot path).
- `prime sieve` (arithmetic + list ops).
- `gen_server` ping-pong (behaviour-call hot path).
- `ets` lookup / insert at depth.

Bar: the dispatch-dominated members of this class (`fibonacci` and, on
the messaging side, message-saturation throughput) are gated at
**best-achievable-by-the-in-scope-interpreter**, not 1.5x (ADR 0019). The
remaining members (sieve, gen_server, ets) ride the GC/messaging/
scheduling substrate levers and the aggregate application gate.

**Dispatch-dominated floor (ADR 0018 + ADR 0019).** This is named
explicitly rather than left silent. `fibonacci` is a near-pure *dispatch*
microbench (plain call/recursion, no lists, no spawn, no bignum); after
the narrow-`Term` flip and the A4/A5 dispatch audits its residual is
genuine per-instruction dispatch cost -- the structural cost a safe-Rust
*switch* interpreter pays that C BEAM's threaded-code interpreter (itself
feeding a copy-patch BeamAsm JIT, `emu_flavor=jit` on the pinned `erl`)
does not. ADR 0018 established that ~1.5x on fib is not reachable by any
v0.6-scoped lever; ADR 0019 generalizes the floor to the
dispatch-dominated class and records WHY: the oracle is a JIT, so the
comparison is interpreter-vs-JIT, and the closing levers are either a
measured regression (switch->threaded dispatch) or a multi-quarter
post-v0.6 effort (DREAM's own JIT, whose ~2x-4x ceiling cannot close
~26x-46x anyway). These workloads are documented at the structural floor;
the deviation is flagged loud, never hidden. The production-grade
commitment lives in the **aggregate application gate** (Application-latency, ADR
0019) -- a realistic mixed app within ~1.5x -- not on the dispatch
microbenches, which are not representative production paths.

### Workload class 3 -- distribution throughput

The inter-node hot path:

- Raw dist message throughput (small messages; large messages
  with fragmentation; bursts).
- `:erpc` round-trip latency.
- Cluster formation time (N nodes joining cold).

Bar: within 1.5x of C BEAM on each. Fragmentation correctness is
a hard prerequisite (v0.6-IN backlog item).

### Workload class 4 -- cold-start latency

The operator-facing latency:

- `dreamvm daemon` boot to ready state (no app start).
- Phoenix acceptance app cold start (full OTP boot + Phoenix
  endpoint listening).

Bar: <100ms cold-start for the daemon without an app; under 1.5x
of equivalent `erl -boot` cold start for the Phoenix app.

v0.5 measured ~1030ms for the Phoenix-app cold start. Closing the
gap to <100ms (10x reduction) needs one of: AOT prebake of the
OTP boot script, Tier 2 JIT lifting the boot path, or aggressive
code-server caching. The contingent JIT Tier 2 work is gated on
this measurement.

## Per-crate performance budget

Every crate's scope doc declares:

- **Workload.** What operation matters. ("load factorial.beam";
  "interpret one reduction"; "atom interning lookup".)
- **Budget.** The numeric bound. (`< 50us per .beam load`; `<
  20ns per instruction dispatch`; `< 100ns per atom lookup`.)
- **Benchmarks.** The criterion or built-in benchmark that
  measures the workload against the budget.

"Don't be embarrassing" is acceptable as a budget for cold paths
when named explicitly. A scope doc that says `Cold path: don't be
embarrassing -- targets within 10x of C BEAM, not measured` is
honest; one that omits the bar is not.

## Not doing unnecessary work

The baseline is "don't do unnecessary work in the first place,"
not "optimize later." A reasonable implementation that avoids
gratuitous allocation, gratuitous cloning, and gratuitous
indirection clears most bars without an optimization pass. The
point of measurement is to catch the cases where reasonable code
happens to be wrong, not to chase a number.

Cost compounds: a 10ns extra step on a per-instruction hot path
is visible on a million-instruction benchmark. Per-instruction
work gets the closest reading.

## Worth doing without a benchmark

When the change preserves or improves readability:

- Consolidate redundant work (one pass instead of two).
- Pick the right data structure (HashMap when you want lookup,
  not Vec scan).
- Avoid an obvious unnecessary clone.

These are fine to land without a microbenchmark. The cost of being
wrong is small (the code was already cleaner); the cost of
benchmarking every cleanup is high.

## Need a benchmark first

When readability cost is real:

- Clever encoding (NaN-boxing, custom interners, bit-packed
  representations beyond what the design document already
  specifies).
- Big-O improvements without a realistic N.
- Optimization on a cold path.
- Branch hints, `#[inline(always)]`, manual loop unrolling.
- `unsafe` per ADR 0009 (>=20% measured improvement on a
  realistic workload, behind a per-crate Cargo feature gate).

These need a microbenchmark showing the improvement is real
before they land. "I think this is faster" is not a reason;
"this is 3x faster on the hot-path benchmark" is.

## The CONTINGENT items

Several v0.6 items are CONTINGENT on the perf bar -- they land
only if the measurement says they need to:

- **JIT Tier 2** (type-specialized dispatch). **DECIDED: DEFER,
  substrate-first (ADR 0017).** Tier 1 + LatencyPolicy + multi-scheduler
  + narrow `Term` (ADR 0013) is the v0.6 baseline. The bar is RE-MEASURED
  under the multi-scheduler daemon after the substrate program lands;
  Tier 2 triggers only if a workload class still misses 1.5x *and* a
  profile attributes the residual to interpreter dispatch (not GC,
  allocation, message-passing, or scheduling, which Tier 2 does not
  fix). If it triggers, the `dreamvm-types` lattice consumer wires in.
  Tier 2 cannot precede narrow `Term`: it specializes over the term
  representation, and there is nothing to specialize to over a boxed
  `Term`. **Trigger refined by ADR 0018** after the post-N3
  re-measurement + A4/A5 audits: a dispatch-attributable residual arms
  Tier 2 only when the interpreter-side dispatch levers (instruction
  encoding / superinstructions, IR instruction-count reduction,
  switch->threaded dispatch) are ALSO exhausted *and* the residual gap is
  within the ~2x-4x a template JIT can plausibly close. fib's
  pure-dispatch residual met the *letter* of ADR 0017's trigger and still
  did NOT arm Tier 2 (the dispatch *mechanism/encoding/count* levers are
  un-pulled, and ~2x-4x cannot close fib's ~61x regardless).
- **X-register file scale** (NaN-boxing / tagged pointer rep).
  Current per-process memory floor is ~32KB (1024 x_regs * 32B).
  At 10k processes that's 320MB just for register files. If the
  perf bar measures spawn / memory footprint as a gating factor,
  this lands; otherwise the floor stays.
- **CATree ETS backend.** Current `read_concurrency` /
  `write_concurrency` flags are accepted but inert (no per-key
  sharding). If concurrent ETS reads under multi-scheduler show
  contention beyond the bar, the CATree backend lands; otherwise
  the sorted-Vec / HAMT shape stays. **Measurement rig:**
  `crates/dreamvm-ets/benches/ets_ops.rs` (`cargo bench -p
  dreamvm-ets --bench ets_ops`) drives concurrent insert / lookup /
  `update_counter` on a single table at 1 vs 4 writers/readers; the
  contended-writer-vs-baseline gap is the CATree /
  `decentralized_counters` signal (the `set/4w_rwc` case shows the
  flags are currently inert). See the bench header.
- **Lock-free atom-table read path.** Current `RwLock<HashMap>`
  is contended only at module load. If atom-intern throughput
  appears in profiles under multi-scheduler workload, the
  hazard-pointer rewrite lands; otherwise it doesn't.
- **Per-pool GC variation, `unsafe-gc` arena, `unsafe-threaded-
  dispatch`, `unsafe-mailbox-linked-list`.** All per ADR 0009 --
  evidence gate is >=20% improvement on a realistic v0.6
  workload, behind a feature gate (default off). If the safe
  path meets the bar, the unsafe paths stay deferred.

Each of these is a real v0.6 candidate that ships only when the
measurement makes it necessary. "We might need this someday" is
not a v0.6 trigger.

## What DREAM does not promise

- **"Faster than C BEAM out of the box."** Beating C BEAM is not
  the design goal; matching it (within 1.5x worst case, comparable
  or better on average) is.
- **Sub-millisecond GC pauses.** The DREAM GC is generational
  copying with bounded pause; not hard-realtime engineered. No
  hard-realtime claim.
- **Zero-allocation hot paths.** DREAM allocates where the design
  calls for it. Allocation is not the enemy; gratuitous
  allocation is.

## Regression discipline

The per-release benchmark sweep is a gate. Each release-readiness
walk includes a run of the criterion suite + a comparison against
the previous baseline. v0.6 is the first release where production
perf gating is a hard requirement; v0.7+ inherits the same
discipline.

A regression beyond the named bar blocks the release. A regression
within the bar is logged in the release notes with the trade-off
that justified it.

## Honesty

Performance claims have workload + budget + measurement. "DREAM
is 2x faster than C BEAM" is meaningless without naming the
workload; "DREAM runs the `ring` benchmark in 1.2x of C BEAM on
$hardware, measured by criterion against OTP 29.0.1" is the shape
we accept.

Gaming a benchmark (special-case-ing the input, hand-tuning for
a single corpus, picking the workload that flatters DREAM) is
the explicit anti-pattern. The benchmarks live in the workspace,
the methodology is documented, the OTP version is pinned;
reviewers can re-run the numbers.

## Measurement infrastructure

The throughput comparison harness lives at `scripts/perf-
throughput.sh` (sibling to the per-crate `criterion` benches).
It drives the same `.beam` modules through both the `dreamvm` executable
and `erl -noshell` against the pinned OTP, with one wall-clock
oracle per workload class.

Cold-start measurement: the in-process criterion rig
`crates/dreamvm/benches/cold_start.rs` (`cargo bench -p dreamvm
--bench cold_start`) times the Class-4 boot-to-ready latency,
splitting the bare scheduler-init floor from the full OTP kernel
boot to a ready node (kernel_sup + code_server + file_server_2 up,
no app started); read `kernel_boot_to_ready` against the
`<100ms` daemon-no-app bar. The end-to-end release-binary
cold-start script (`scripts/perf-cold-start.sh`) and its v0.5
baseline (~1030ms for the Phoenix app, full OTP + Phoenix boot)
remain the starting point for the Phoenix-app figure.

Both scripts run in the release-readiness walk; on a regression
they block the readiness gate.

**Contention-class measurement rigs** (criterion, scaling rather
than C-BEAM-relative -- they answer "do DREAM's own contention
guards hold as the lock / scheduler count scales," informing the
CONTINGENT triggers above):

- `crates/dreamvm-ets/benches/ets_ops.rs` (`cargo bench -p
  dreamvm-ets --bench ets_ops`) -- ETS insert / lookup /
  `update_counter` at 1 vs 4 concurrent writers/readers on one
  table; the contended-writer-vs-single-writer gap informs the
  CATree / `decentralized_counters` triggers.
- `crates/dreamvm/benches/sched_contention.rs` (`cargo bench -p
  dreamvm --bench sched_contention`) -- multi-scheduler throughput
  as scheduler count scales (N=1,2,4) on a CPU-storm and a
  cross-scheduler message-storm workload; flat per-thread
  wall-clock as N rises = the contention guards (per-scheduler
  inbox, work-stealing run queue, steal-on-idle) hold. Informs the
  contention-class triggers.

Both bench headers document how to read the numbers and which
trigger each case informs. Criterion stores its own baselines;
no numbers are committed as assertions.
