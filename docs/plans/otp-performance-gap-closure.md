# OTP performance gap closure

## Purpose

This plan owns the continuing measured-performance program for DREAM. The
[performance status](../perf/status.md) owns current numbers, dated
[performance runs](../perf/runs/) own evidence, crate scopes own implementation
contracts, and ADRs own durable architecture decisions. This plan owns
priority, dependency order, evidence gates, and the conditions for moving from
one performance class to the next.

DREAM and erly are pre-1.0, so an internal Rust API or representation may be
replaced when evidence supports a cleaner and faster design. Exact BEAM
behavior remains mandatory. A candidate that changes exceptions, ordering,
reductions, fairness, distribution output, or another OTP-visible result is a
correctness regression regardless of its speed.

The [runtime architecture plan](runtime-architecture-ceiling-removal.md) owns
the structural prototype and migration program exposed by this attribution
loop. This plan remains the authority for workload priority, physical-work
attribution, integrated retention, and baseline updates. Representation-local
work pauses when it would deepen a mechanism scheduled for a structural
tournament.

## Outcome

The first outcome is that no representative supported workload remains 10x or
more behind the pinned OTP runtime on its authoritative metric. Work then
continues through the 4x class and toward the 1.5x performance bar. A row does
not disappear merely because one suspected implementation branch was rejected.
It remains a maintained acceptance row until the measured gap moves.

The program also delivers a reusable evidence system that can answer:

- which runtime layer owns a gap;
- how much of the full workload a candidate can remove;
- whether cost comes from generated code, a helper, term ownership, allocation,
  GC, scheduling, locking, I/O, or protocol work;
- which type facts reach native lowering and where proof is lost; and
- what became the next owner after an improvement landed.

## Active emergency frontier

C1/C3 performance recovery has a stricter acceptance target than the staged
OTP gap classes below. Every maintained metric must match or improve the
qualified pre-arc product or pinned OTP. For a lower-is-better metric, the
ceiling is the larger reference value; for throughput, the floor is the
smaller reference value. A pre-arc win over OTP therefore needs OTP parity,
while a pre-arc loss needs at least recovery to that earlier performance.
Use matched existing workloads and account for measurement noise. CPU and
execution time lead the work; memory remains an acceptance observation rather
than a reason to delay fixing execution regressions. Compatible generated
execution and useful scheduler scaling are part of this recovery objective.

The [current C1/C3 product measurement](../perf/runs/c1-c3-current-runtime-2026-10-09.md)
now supplies a quiet-host comparison with both pinned OTP and the reconstructed
pre-arc default and interpreter. Process/message, term and application work
regress materially; JIT loss alone does not explain the controls. Recover and
improve representative CPU and application time over that product while
retaining one authority and exact behavior. Use current hot paths to select
work, including repeated term qualification and construction, call-trace
preparation and resident/message work. Restore compatible generated execution
through the existing native-code design. Small metadata or memory differences
are not the primary frontier.

Ordinary birth spreading uses the existing target admission and parent-ACK
protocol, but fixed residency cannot enforce a later online-scheduler decrease.
Acceptance also needs owner-granted transfer of unbound residents to an online
physical scheduler and offline suspension of explicitly bound residents.
A global slot-capacity counter alone does not preserve OTP scheduler IDs or
accounting. This is a required execution boundary, not an optional placement
policy experiment.

The table and attribution below preserve the preceding baseline's frontier.
They do not characterize the interpreter-only C1/C3 product; the linked current
record and performance status own the new measurements. Unmeasured application
scaling and distribution gaps remain open rather than being inferred from the
old movement implementation.

The preceding full v0.8 baseline placed these rows in the 10x class:

| Priority | Workload | Recorded signal | First attribution question |
| ---: | --- | --- | --- |
| 1 | Phoenix saturation | The last migration-era baseline put OTP/DREAM at 20.40x at +S1 and 2,064x to 5,966x at +S4 through +S16; a current fixed-residency baseline is missing | What fixed-owner process, message, and cross-home work owns the current single-level and multi-scheduler gap? |
| 2 | Socket receive in list mode | 48.25x instructions and 31.16x cycles | How much work belongs to byte-list construction, collection, evacuation, and promotion? |
| 3 | Process and message protocols | Gen-server, daemon ping-pong, and daemon mixed retain roughly 10x to 16x counter gaps | Which dispatch, mailbox, ownership, continuation, timer, lookup, or cross-home step first introduces the cost? |
| 4 | Application compilation | 18.90x application-only wall time | How much belongs to interpreter/native coverage, terms and maps, roots and GC, code loading, and code-server coordination? |
| 5 | Binary parsing | 17.27x instructions and 21.18x cycles | Which shared bit-match runtime or ownership cost remains outside the already rejected local generated-code branch? |
| 6 | Sieve | 14.92x wall time | Is the current owner the list helper, allocation and GC, native coverage, or uninterrupted native work? |

The Phoenix collapse comes first because its shape is pathological and may hide
ordinary scheduler improvements. Socket-list and process/message attribution
can proceed independently. Binary parsing remains an emergency acceptance and
negative-control row, but its previous local code-generation specialization is
closed until a new generated-body profile supplies a material ceiling.

The first fixed-work observer identified the scaling owner in the retired
movement implementation.
Fast-resume attempts, accepts, and declines are exactly zero at +S1, +S2, and
+S4, which rejects registered-socket quietness as an owner for this path.
Disabling serving-time stealing improved DREAM 3.80x at +S2 and 16.30x at +S4,
restoring +S1-level throughput. Serving-time steal and migration policy
therefore owned essentially the full observed scaling reversal. A separate 6.5x
to 7.2x fixed-work gap remains after stealing is disabled and routes to the
normal-slot process and message ladder. A repeated +S2 fixed-work row logs
1,492 migrations, approximately 0.466 per request, while a matched one-request
control logs zero. This supports request-path migration churn without yet
identifying its lifecycle step. July's healthy +S4 gate logged roughly 15,000 to
17,000 migrations, so raw volume is not causal by itself. The observer
throughput is historical evidence, not a replacement for the current
fixed-residency baseline. See the
[fixed-work scheduler observer](../perf/runs/phoenix-fixed-work-scheduler-observer-2026-08-02.md).

The Red watchlist currently includes ring, ETF round trip, counters after the
retained native lowering, and Jiffy decode. These rows are validation consumers
for emergency work that changes shared process, term, helper, or representation
cost. Yellow startup, distribution, scalar execution, and memory rows remain
regression controls. Current ratios live only in the status page so this plan
does not become a second baseline.

## Measurement order

Use the cheapest trustworthy signal that answers the current question:

1. Fixed-work VM counters and process-scoped retired instructions are the
   ordinary loaded-host loop.
2. Profiles, call chains, allocator traces, cache events, and scheduler timing
   explain the physical owner in matched diagnostic runs.
3. Quiet-host cycles, wall time, throughput, latency, faults, PSS, and RSS run
   after a meaningful improvement batch or when the decision inherently
   depends on those signals.

Another process does not add to a process-scoped instruction count, but shared
caches, memory bandwidth, placement, and frequency can still perturb cycles.
Loaded-host instruction results are directional until the quiet checkpoint.

Each workload names one authoritative metric. A retained candidate must improve
that full-workload metric and the physical signal predicted by its hypothesis.
Retired instructions are mandatory for candidates that claim to remove executed
CPU work, but they are not a universal gate for scheduler contention, cache
layout, I/O, or memory work.

Architecture enablers are a separate change class. A neutral change may land
when it establishes a demonstrably better invariant, safety property, API,
deletion seam, or required input to an accepted migration step, has a named
consumer, and introduces no material performance or process-density regression.
It is documented as enablement rather than a performance win.

Every representation, process, scheduler, mailbox, register, and native-cache
packet includes decomposed memory and lightweight-process density. A throughput
win that makes idle or lightly active processes materially heavier does not
satisfy runtime acceptance.

## Evidence packet

Every active subject produces one machine-readable packet and one compact human
record. Extend existing scripts and xtask commands rather than creating an
unrelated benchmark system. The packet carries:

- exact fixture, executable, input, work, scheduler, host, and result identity;
- DREAM and pinned-OTP values for the authoritative metric;
- repetitions, interleaving, control or boot share, and instrumentation mode;
- phase and ownership counters normalized per request, message, byte, term, or
  native invocation;
- tier attempts, completions, typed rejections, deoptimizations, yields, and
  resumes;
- allocation, clone, copy, root, collection, movement, and reclamation work;
- queue, send, receive, wake, park, fixed-owner continuation, and exact decline
  reasons where relevant. Historical packets may retain retired steal and
  migration counters when clearly labeled;
- native-body self samples, helper-inclusive call-chain samples, and exact
  helper invocation counts as separate views;
- attributed, lost, and unattributed profile samples plus the maximum removable
  full-workload share; and
- the correctness oracle, candidate prediction, decision, and next proof.

Domain counters live with their domain. Prefer scheduler-local or thread-local
plain counters and merge only at a stopped-run snapshot. Diagnostic features
must erase from the normal build or prove that the disabled path adds no hot
work.

## Work packages

### Native attribution

- [ ] Define an exact run-local code-lifetime index. Every finalized JIT range
  joins to the existing stable diagnostic definition and producer identity,
  with an epoch that prevents reuse after reload or invalidation.
- [ ] Capture every attempted definition in a representative run, including
  finalized definitions, typed rejections, interpreted coverage, and tier
  counts. A one-selected-entry capture is not a workload denominator.
- [ ] Attribute native-body self samples by definition, BEAM offset, and
  synthetic source kind.
- [ ] Attribute shared Rust helper samples through call chains only when the
  native calling site is unambiguous, and report helper counters separately.
- [ ] Emit deterministic JSON and compact text with opportunity ceilings and
  explicit lost and unattributed totals.
- [ ] Add a dynamic type and representation census that distinguishes available
  facts, consumed facts, emitted guards, and materializations.

AOT remains a private deterministic inspection surface for the compiler shared
with JIT. This program does not reopen loader-integrated AOT, archive reuse, or
AOT startup work.

### Scheduler and process attribution

- [x] Add feature-gated scheduler-local fast-resume attempt, success, and exact
  first-decline counters.
- [ ] Distinguish idle socket registration from pending socket delivery, port
  work, runnable siblings, cross-scheduler inboxes, timers, and observability
  gates when a measured fast-resume workload requires the distinction. The
  historical Phoenix path records zero attempts and does not authorize a
  quietness-policy change.
- [ ] Add fixed-work queue residence, wake, park, local send, sibling send,
  fixed-owner continuation, and switch counters one domain at a time.
- [ ] Build the raw send/receive through ring, gen-server, daemon, and Phoenix
  semantic ladder.
- [x] Run the fixed-work assembled Phoenix observer before changing scheduler
  policy. Exact zero fast-resume attempts rejected the registered-socket veto;
  the historical steal-off A/B identified the now-retired serving movement
  path as the scaling owner in that implementation.
- [ ] Establish the new fixed-residency +S1, +S2, and +S4 baseline with owner
  queue residence, local and sibling delivery, wake, park, and continuation
  counters. Do not infer current redistribution cost from the historical
  movement packet.

### Term and GC attribution

- [ ] Count cons and box construction, ownership transfers, deep copies,
  requested and retained words, collections, evacuation, promotion, and
  reclamation without term-content observation.
- [ ] Run socket list receive across packet size, count, lifetime, checksum,
  discard, heap reservation, and full-sweep cadence.
- [ ] Select a builder, fragment, collection-policy, or representation candidate
  only after the movement census supplies its full-row ceiling.
- [ ] Validate any shared term change against ETF, Jiffy, compiler, message,
  GC, memory, and binary controls.

### Compiler and native boundary attribution

Further owner-local micro-optimization of the static BIF registry and
`DreamModule::resolve_function` name-and-arity index is closed until
representative counters show a new material share. Their measured lookups are
single-digit nanoseconds, and no candidate confined to either index has a
credible path to the 2% integrated floor. This decision does not cover
`function_at_ip` or its separate entry-IP index. Keep the measured rows as
regression anchors and route new work through the scaled compiler and
native-boundary counters below. See the
[frontier audit](../perf/runs/bif-ir-resolution-frontier-2026-08-11.md).

- [x] Run scaled EEx and Plug with JIT on and off and record integrated
  instructions and time, scheduler and message counters, root and GC movement,
  aggregate term and dispatch profiles, and successful native finalizations.
  The [scaled compiler
  attribution](../perf/runs/scaled-elixir-compiler-attribution-2026-08-11.md)
  finds that the current JIT removes 7.50% of control-subtracted EEx
  instructions and 3.87% of Plug instructions by removing interpreter
  dispatch. Clone, compare, and drop retain 33% to 37% self share while GC,
  messages, and scheduling do not explain the mode delta. The current hook and
  funnel remain expiring authorities, so this result sets a C5 retention bar
  rather than selecting another legacy JIT optimization. C1 consumes the term
  and root observations without reopening legacy `Term` ownership.
- [x] Test whether the current JIT's generated-text inventory creates an
  instruction-front-end cost large enough to constrain C5 work now. The
  [scaled native front-end
  attribution](../perf/runs/scaled-native-front-end-attribution-2026-08-11.md)
  records instruction-cache and iTLB events in separate nonmultiplexed blocks.
  Extra front-end stalled cycles are a conservative 0.101% of EEx-200 and
  0.631% of Plug interpreter cycles after same-mode control subtraction. Total
  L1 instruction-cache misses fall, refill traffic rises, and iTLB directions
  are mixed. This rejects a dedicated current text-layout or cache optimization
  at the 2% integrated floor. Preserve the evidence as a future C5 locality
  constraint without extending the expiring hook or legacy text owner.
- [ ] Give the future C5 product aggregate workload counters for native
  admission attempts, re-entry, typed rejections, completions,
  deoptimizations, yields, and resumes. The current exact-site observer and
  successful dump inventory do not provide that denominator, and extending
  the expiring hook is not a prerequisite.
- [ ] Count read-only native shim hits and term clone/drop work before adding a
  borrowed operand path. Prove source/destination alias safety per site.
- [x] Count interpreter and native map-update sites, sizes, temporary scratch,
  output builders, and entry cloning before reopening the previously
  low-ceiling residual. The
  [scaled map-update attribution](../perf/runs/scaled-map-update-attribution-2026-08-11.md)
  finds that native flat-map completions cover only 0.063% of EEx-200 and
  0.268% of Plug completed update sites. Large-map native deoptimization is
  negligible. Interpreter volume is dominated by already structurally shared
  HAMT updates; flat-entry transfer remains C1 movement evidence. No
  non-expiring disjoint owner clears the 2% integrated floor, so this row lands
  backend-neutral diagnostic counters and selects no runtime optimization.
- [x] Distinguish the normal trapped code-service load path from the synchronous
  fallback and measure module batch size, slot duration, code-server query
  frequency, and contended lock time. The
  [scaled code-service attribution](../perf/runs/scaled-code-service-attribution-2026-08-11.md)
  finds `ensure_loaded` dominates explicit-service volume, but its positive
  scaled-minus-control elapsed sums stay below 0.3% of the preceding integrated
  task-clock authority. Those overlapping wall durations are routing evidence,
  not CPU or integrated shares. Together with the preceding profile's broad
  worker-pool ceiling, they reject code-service optimization at the 2% floor.
  The retained observer is diagnostic only; ordinary builds erase it.
- [ ] Run sieve across interpreter, JIT, AOT, and OTP while measuring helper and
  GC ownership plus uninterrupted native duration and competing-process tail.

## erly boundary

Current emergency profiles point to DREAM-owned runtime policy and
representation rather than an erly primitive. Open erly implementation work
only when the generic primitive accounts for a material integrated DREAM share.
Change erly first and adapt DREAM in a separate coherent commit.

Independent erly measurement may cover bulk ETF, distribution codecs, BEAM
parse/disassembly, portable hashing, and identity clone/hash pressure when a
pool slot would otherwise be idle. A microbenchmark alone does not authorize an
identity, codec, parser, or protocol redesign.

## Parallel execution

The primary maintainer owns schemas, architecture, OTP adjudication, dependency
order, integration, retain-or-revert decisions, and quiet-host checkpoints.
Four isolated workers may own these non-overlapping lanes:

| Lane | Initial ownership |
| --- | --- |
| Native attribution | Backend-neutral diagnostic contracts and offline attribution tooling |
| Compiler index | The narrow JIT publication seam and exact live definition inventory |
| Scheduler and process | Scheduler-domain counters and fixed-work messaging fixtures |
| Term and GC | Ownership and movement counters plus socket-list fixtures |

Only one worker edits the JIT compiler core, scheduler ownership policy,
process table, or term representation kernel at a time. Shared contracts land
before their parallel consumers. Cross-repository erly work uses an isolated
erly worktree and lands there before its DREAM adapter.

## Self-expanding loop

For each active row:

1. Reproduce the exact result and authoritative metric.
2. Decompose it with the smallest semantic workload ladder.
3. Attribute physical work and calculate the maximum removable share.
4. Add newly evidenced owners and split broad opportunities by layer.
5. Re-rank by class, pathological shape, shared leverage, ceiling, risk, and
   absolute user impact.
6. State a candidate, expected counter change, full-row prediction, semantic
   risk, and revert condition.
7. Prove OTP behavior and runtime invariants before optimization.
8. Interleave candidate and control with identical work and instrumentation.
9. Retain, revise, reject, or route the candidate.
10. Re-profile the retained tree and update the frontier from the new owner.

Raw hypotheses remain in their source inventory until they name a workload and
discriminating experiment. Measurements and negative experiments live in dated
repository run records. This plan retains only active work packages and gates.
The status page changes only when a maintained baseline, current owner, or
retained decision changes.

## Commit and checkpoint discipline

Follow the [working loop](../process/loop.md) for recoverable branch checkpoints
and integrated candidates. Use focused workload and counter checks while
iterating. Before retaining a meaningful optimization batch, run `just gate` on
the integrated candidate. Run the full preflight only at the plan's final
integration checkpoint, not after every experiment.

An optimization is retained only when it preserves OTP behavior, moves the
predicted physical counter, materially improves the representative workload's
authoritative metric, avoids unexplained fairness, tail, memory, or sibling-row
regressions, and leaves a durable evidence record. The default opportunity
filter is at least a 5% full-row improvement or a 20% owner-local improvement
with a credible path to at least 2% integrated impact.

Bank counter-supported improvements before stopping the pool for a quiet-host
baseline. Rebaseline when accumulated impact is meaningful, the owner changes,
or the decision depends on a noise-sensitive signal.

## Completion gates

- [ ] Native runtime samples join exactly to source and helper evidence without
  stale-address or false-helper attribution.
- [ ] Every maintained 10x row has been materially reduced below the emergency
  class with exact OTP behavior preserved.
- [ ] Every maintained 4x row has been materially reduced below the Red class
  or has a measured, owned constraint that remains visible.
- [ ] The opportunity loop, evidence packet, and counter contracts are usable
  for newly discovered workloads without inventing another tooling stack.
- [ ] The final meaningful batch has a quiet-host baseline recorded in
  `docs/perf/runs/` and reflected in `docs/perf/status.md`.
- [ ] DREAM and erly gates pass at the final integration checkpoint.
