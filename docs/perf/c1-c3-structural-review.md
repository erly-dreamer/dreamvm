# Why C1/C3 has not recovered performance

Research date: 2026-10-12.

This is a dated review of its captured sources. Later recovery evidence and
planning implications are maintained in [recovery lessons](c1-c3-recovery-lessons.md)
and the [joint delivery plan](../plans/runtime-architecture-ceiling-removal.md).
Older catastrophic ratios below are not current-tip measurements.
Documentation effect: maintainer research and implementation priorities.

## Judgment

C1/C3 removes real representation and ownership ceilings, but its current
consumers introduce or retain expensive operation boundaries. Compact storage
does not bound the work performed around each stored word. The leading
hypotheses concern how execution uses the selected owners: admission, semantic
access, construction, message publication and native continuation.

A pre-cut profile found substantial cold-entry directory work in the term JIT
experiment. The current service bounds expiry checks to a rotating 32-row
slice, compacts the full prefix only after finding an expired row, returns
early when its authoritative term-entry directory is empty, and skips the
integer-only source-wide negative scan for term observations. A post-cut paired
screen measured small lower counters on Mix rebuild and no-op, with median
task-clock changes of -0.59% and -1.01%. The result is design-only: it shows no
material regression, but no meaningful speedup or basis for JIT promotion. The
earlier profile is not a current cost verdict. See the [cold refusal readiness
screen](runs/c1-c3-broader-runtime-2026-10-11.md#cold-term-refusal-readiness-screen-2026-10-12).

The ordinary runtime has a separate, larger recovery problem. Its compiler and
message gaps survive many useful corrections. Broader measurements now expose
large losses in map-free ETF, shared counters and even a one-cell identity
append. Useful current callers identify repeated semantic qualification,
general call/continuation machinery and service work. Some current paths do
work proportional to existing heap contents. Historical code-publication
profiles also identified repeated collection copying, but the current snapshot
implementation shares unchanged buckets. The remaining compiler gap is not
attributed to that addressed mechanism; the inactive term experiment's
directory issue is a separate promotion blocker.

The evidence supports changing these operation interfaces where necessary.
It does not establish that more opcode coverage, another fitting writer, or
smaller control objects will recover the basket. It also does not establish
that the single-authority architecture is intrinsically uncompetitive.

Retaining a change does not require a speedup when it improves the design,
preserves correctness and avoids a material regression. Simpler ownership,
clearer lifetime boundaries and deletion of unnecessary machinery are useful
outcomes in their own right. Record those outcomes separately from measured
CPU gains. They do not establish performance recovery or qualify a slower
experimental engine for promotion; those decisions retain their measured
acceptance bounds.

The assumption to revise is that replacing owning values with compact words
would preserve the predecessor's inexpensive operation paths automatically.
The migration also replaces shared backing with receiver copies, reusable
ordering state with operation-local schedules in some comparisons, and direct
reads/builds with transactional protocols. Those changes can add structural
CPU costs even as the ownership model improves. Recovery needs an inexpensive
common operation by construction, with broader custody established when the
operation actually needs growth, effects or suspension.

This review makes no runtime changes. ADR 0055's mixed scalar and canonical
CallExt candidate is slower on the complete counter row and is rejected. Its
runtime laws pass, but the repeated canonical operation boundary remains the
leading structural issue for the next execution cut. The
[performance status](status.md) remains the measured standing, and the
[current-runtime record](runs/c1-c3-current-runtime-2026-10-09.md) preserves
the qualified campaigns. The existing continuation plan also permits
revisiting [native coverage and execution policy](../plans/runtime-architecture-continuation.md#broader-native-coverage).

## Comparison boundary

The subsequent [broader runtime measurements](runs/c1-c3-broader-runtime-2026-10-11.md)
extend this review beyond compiler and message work. The full authored ETF
roundtrip is about 56.8 times the historical product's raw task time and
contains no maps. Shared counters regress about 38 times on the same measure;
the bounded identity-append control about 913 times. Task time is whole-command
CPU consumption, not wall time. Current frame-pointer callers now separate
several of these operation boundaries without assigning predicted savings.

"Ordinary default" means the current C1/C3 runtime with its bounded integer
JIT. "Term experiment" means the same source with only the direct,
default-off `dreamvm-jit-cranelift/scoped-term-control-jit` feature added.
The experiment extends generated control around canonical term operations;
it does not replace the default JIT or the heap authority.

The historical source is the revision associated with the full v0.8 benchmark
baseline, paired with its recorded erly revision. Its reconstructed default
retains the previous collector, term representation, jemalloc and JIT. The
archived interpreter source matches that revision's Git blob. This is a useful
product comparator, but it changes several architectural components together.
Its bare command runtime embeds older OTP and Elixir versions. The historical
Mix campaign explicitly uses the same external OTP 29.0.5 and Elixir 1.20.3
roots as the current campaign. Historical Mix is an earlier qualified campaign,
not a newly interleaved old/current measurement.

All current rows below use one frozen ordinary release. The command campaign
interleaves current, experimental, historical and pinned-OTP executables on
CPU 2 with one scheduler. Mix campaigns pair each DREAM executable with OTP
and run the two DREAM campaigns serially. Command times include startup.

| Workload | Pre-arc default s | Ordinary default s | OTP s | Recovery ceiling s | Current / ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fib 35 | 0.099 | 0.223 | 0.139 | 0.139 | 1.60 |
| Mutual recursion | 0.067 | 0.153 | 0.101 | 0.101 | 1.51 |
| Tail chain | 0.157 | 0.241 | 0.191 | 0.191 | 1.26 |
| Ring | 0.160 | 1.005 | 0.110 | 0.160 | 6.28 |
| Gen_server | 0.204 | 1.271 | 0.099 | 0.204 | 6.23 |
| Mix app rebuild | 4.539 | 43.246 | 0.358 | 4.539 | 9.53 |
| Mix no-op | 1.078 | 4.807 | 0.227 | 1.078 | 4.46 |

The recovery ceiling is the slower of the qualified historical and OTP
references. Meeting it would recover this user's minimum objective; the
standing representative OTP parity objective remains separate. Every row
still misses its ceiling. Rebuild needs about an 89.5 percent time reduction,
ring and gen_server about 84 percent. Small leaf wins cannot close those gaps.

The accepted authority-closeout interpreter measured 68.801 seconds for Mix
rebuild and 3.123 seconds for ring. Subsequent cuts reach 43.246 and 1.005.
Those campaign comparisons demonstrate substantial recovery without isolating
individual changes. Integer JIT restoration also removes most of the earlier
interpreted recursion cost. The remaining problem is that these improvements
have not yet reached the preceding product's efficiency.

## Which structural benefits have reached consumers?

| Change | Benefit actually delivered | Missing performance consequence |
| --- | --- | --- |
| Copyable 64-bit execution words | Register, root and resident storage no longer owns a graph through each value | Semantic consumers still qualify sources and assemble general operation state around word access |
| One coallocated B5 process heap | One physical owner, compact storage and exact object-start metadata | Some small builds/imports still reconstruct directories, scan spare capacity or replace existing contents |
| One typed root authority | Moving installation and collection enumerate the actual holders consistently | Fitting publication still sometimes copies root lists or prepares machinery needed chiefly by moving/suspending outcomes |
| C3 ResidentStore and RunLease | One resident, membership and mutable execution owner | Local operation APIs still perform discovery, preadmission, restoration and general terminal preparation |
| Per-artifact native ownership | Bounded VM-local text/binding lifetime with exact generation custody | Hot admission and invocation can repeatedly perform service lookup and static qualification |
| Scoped term-control execution | Actual generated invocation uses the original term, root and semantic consumers | Most semantic work remains in Rust helpers, calls end the region, and admission itself regresses |

These are distinct outcomes. [ADR 0051](../decisions/0051-production-before-reversible-policy.md)
explicitly selects conservative first production implementations and leaves
reversible policy to continuation. File 02's correctness and deletion
acceptance therefore supplies a usable ownership base. It supplies no proof
that these consumers have the required CPU cost.

## Current ordinary callers: complete operations matter

The [broader campaign](runs/c1-c3-broader-runtime-2026-10-11.md) uses a separate
same-source frame-pointer release to recover useful ordinary Rust callers.
It changes diagnostic build flags, not runtime source. Frozen normal
executables supply the performance comparisons. The original DWARF recordings
remain valid leaf evidence, with their earlier caller limitation intact.

Three observations strengthen the structural diagnosis:

- ETF's decoded-versus-original compound comparison is 28.63 percent inclusive,
  codec continuation 8.99 percent and running-root GC 2.02 percent, in separate
  branches. Comparison includes useful graph traversal and repeated lexical
  source, resident-role, child and root qualification. Trace-retirement polling
  and clock observation are separately material. There are no maps; reused
  `MapUpdate` names do not identify a map algorithm.
- Identity append returns its original root without cons copying. It still
  installs general yielding state and schedules admission-owner retirement.
  Retirement restores the loan and re-enters the same slot. Current callers
  expose carrier copying, route/context work, root admission and allocation
  tracking. This is not necessarily a queue roundtrip or a new quantum.
- Shared-counter updates finish under the same withdrawn scope, but still
  rebuild synchronous invocation/settlement machinery. Retained argument
  projection is 8.84 percent inside the 11.74-percent counter dispatch. The
  shim containing the atomic update has only 0.51 percent self samples,
  including other inline work. Lost historical native loop coverage is
  independently established by source.

These shares are workload-specific. Inclusive parents contain descendants and
must not be added. None establishes how much a proposed design would recover.
Together they reject the idea that required graph copying alone explains the
ordinary gap, or that tuning collection is the next broad answer.

Current Mix callers make the application distinction concrete. Shared semantic
pair processing is 13.86 percent inclusive across generic equality, flat-map
updates/queries, map-element settlement and yielding construction. It is not
exclusively map-update work. Multi-import installation, relocation and writable
construction remain material. Actual rewrite callers include writable append
and completed file-return imports. Collection is about three percent; raw
module preparation is small in rebuild.

No-op has different callers: autoload/code publication, ETS result settlement
and materialization. Historical no-op and full-boot profiles attributed key
iteration to `commit_code_service_candidates` and
`prepare_registration_batch`, which copied existing dispatch/export/function/
ETF collections into successor snapshots in that measured source. Current
publication shares unchanged snapshot buckets and prepares only changed
buckets before publishing. The historical profile does not establish the
current cost of that path, and the remaining Mix gap has no isolated current
publication attribution. It is not evidence that raw parsing dominates
startup.

A separate fixed-work numeric control finds a real positive result: current
worker spans improve on the predecessor and scale 2.59 times from one to four
schedulers, against 1.58 times historically and 3.93 times on OTP. Whole
commands still regress; startup and other command overhead remain separate.
This control establishes
neither message/application scaling nor performance acceptance, but it narrows
the claim that none of the structural changes has reached useful consumers.

## Pre-cut baseline: term admission before the latest directory checks

One additional diagnostic campaign uses the already frozen default and term
executables through the unchanged Mix harness. Each product runs one complete
rebuild/no-op pair, serially, on CPU 2 with one scheduler and no builds.
User-cycle sampling is 99 Hz. Existing artifact-set and no-op preservation
checks pass. Each profile reports zero lost samples.

This is the pre-cut baseline. It predates the current empty-directory readiness
return and the integer-only source-wide negative scan. The paired term
measurement is recorded in the [broader runtime
record](runs/c1-c3-broader-runtime-2026-10-11.md#cold-term-refusal-readiness-screen-2026-10-12).
It measured small lower task-clock on rebuild and no-op, but these pre-cut
percentages and timings still do not describe current admission cost.

These are symbol self shares of sampled user cycles, not inclusive caller
shares, execution counts or predicted wall-time savings:

| Sampled leaf | Default rebuild | Term rebuild | Default no-op | Term no-op |
| --- | ---: | ---: | ---: | ---: |
| `observe_cold_product_entry` | Below displayed 0.7% threshold | 36.65% | Below displayed 0.4% threshold | 15.53% |
| `term_entry_ready` | Absent | 5.01% | Absent | 4.66% |
| Scheduler-thread origin-index admission | 1.87% | 5.04% | 1.52% | 3.28% |
| Scheduler-thread origin-index removal | 2.03% | 4.54% | 1.30% | 4.62% |
| Heap-word rewriting | 6.84% | 2.57% | 4.98% | 2.98% |

The two admission leaves account for about 41.7 percent of the term rebuild's
sampled CPU and 20.2 percent of its no-op CPU. No-op profiles contain only
469 and 741 samples; their small differences are not precise attribution.
Changed percentages have changed denominators: the smaller term-feature
rewriting share does not demonstrate cheaper heap operations.

Disassembly annotation further distinguishes two mechanisms:

- In the pre-cut `observe_cold_product_entry` profile, 87.45 percent of that
  function's local sampled event period concentrates inside cold-row expiry
  compaction. The current source runs this full pass only after its rotating
  32-row slice finds an expired generation; the pre-cut profile does not
  establish the distribution after the current negative-path checks.
- In the pre-cut `term_entry_ready` profile, 88.64 percent of the local period
  concentrates at the artifact-directory slot comparison, including empty
  slots. The current readiness path returns from the authoritative empty
  directory before cold-row or head lookup; a post-cut profile is pending.

The current source checks a rotating 32-row weak-generation slice after an
observation miss. It advances the cursor when that slice is live and compacts
the full occupied prefix only after the slice finds an expired generation. A
full live directory still refuses a new row, but a later miss checks the next
bounded slice instead of repeating full-prefix compaction. Term observation
uses its exact source/head/product range; the source-wide `NoDefinitions` scan
applies only to Integer ABI 2.0.

Term negative results remain scoped to exact weak generations and heads rather
than rejecting an entire source. The readiness path returns immediately when
the authoritative scoped-entry directory is empty. With entries present, an
exact-generation `NoDefinitions` row skips discovery. `Observing` alone does
not prove the artifact is absent: a cold row can expire and be recreated while
the service still owns its artifact, so other states retain the exact lookup.

That path is not the ordinary integer refusal path. Without scoped term
control, the interpreter rejects arities outside 1..=2 and checks that every
argument is Small before calling the integer probe. Integer cold-key lookup is
binary; its cached `NoDefinitions` check remains source-wide. Term observation
uses the exact source/head/product range and no longer runs that integer scan.
A live full directory still checks successive bounded slices and refuses a new
row until expiry creates space. No ordinary caller profile establishes this
residual as material.

The pre-cut term profile sampled the compaction block. It did not prove full
occupancy, name the repeatedly missed heads, or distinguish saturation from
other sources of observation misses. The bounded post-cut screen is recorded
in the [broader runtime record](runs/c1-c3-broader-runtime-2026-10-11.md#cold-term-refusal-readiness-screen-2026-10-12).
Its small lower Mix counters do not establish meaningful speedup, justify an
ordinary integer admission optimization, or qualify native execution.

The pre-cut same-source timing loss was 43.246 to 120.848 seconds for rebuild,
4.807 to 7.609 for no-op, and 1.271 to 1.622 for gen_server. It does not
describe the current cut or account for all of the earlier loss. The cold
readiness screen is a separate bounded measurement and does not close that
larger gap. Matching the default in that older baseline required a 64.2 percent
rebuild time reduction.

Sources: [`NativeCodeService`](../../crates/dreamvm-jit-cranelift/src/native_code_service.rs)
(`find_term_head`, `term_entry_ready`, `observe_cold_product_entry`),
[`selected_native_local_call_entry`](../../crates/dreamvm-interp/src/selected_native_entry.rs),
and [`VmNativeTextLimits::production`](../../crates/dreamvm-native-code/src/vm_text_plan.rs).

## Prioritized findings and follow-on investigations

Priority expresses the next engineering decision, rather than a predicted
percentage of the entire recovery goal.

| Priority | Finding | Evidence strength | Next decision |
| --- | --- | --- | --- |
| P0 | Complete synchronous operation and native CallExt/BIF boundaries | ADR 0056 cut CPU by 14.84% at +S1 and 23.28% at +S4 but was rejected under a since-removed 20% rule; its profile has runtime self costs without usable callers, and its source was deleted. ADR 0057 records a distinct prepared-BIF loop hypothesis for bounded evaluation | Qualify ADR 0057 actual invocation and retirement, then run its paired CPU comparison |
| P0 | Compound comparison has material inclusive cost with unclear traversal and continuation shares | Current ETF and Mix callers plus source | Separate required comparison work from root qualification and service frequency |
| P1 | Ordinary C1 construction/import can do work proportional to existing owner state | Current rewriting samples, source and historical intervention | Identify the current compiler operations that select replacement or broad import preparation |
| Addressed P1 | Historical code publication copied existing collections into each successor snapshot; current snapshots share unchanged buckets | Historical no-op/boot attribution and current changed-bucket source | Do not carry the full-copy mechanism forward as a current Mix cause; the residual Mix gap remains unresolved |
| P2 | Term admission repeatedly maintains bounded directories on the call path | Current sampled CPU, annotation and source | Make nonadmission cheap before promoting or extending the inactive product |
| P2 | Structural map comparison rebuilds ordering schedules that the predecessor could share | Source-proven algorithm difference; current ordered-map frequency unknown | Determine whether repeated nonidentical Hybrid-map comparisons are material compiler work |
| P2 | Generated term regions may remove too little work between expensive boundaries | Source-proven region restrictions; profitability unmeasured | Establish a useful region after admission cost is removed |
| P2 | Messaging replaces cheap sharing with copying plus staged publication | Source, historical JIT-off controls and current large gap | Separate required copying from generic graph reconstruction and lifecycle preparation |
| P3 | Allocation observation and dynamic runtime context amplify temporary work | Current allocator samples and bounded provider qualification | Attribute compiler allocations to their producers before tuning bookkeeping |
| P3 | Fused integer execution still pays entry/publication and command startup | Existing native execution evidence and current command gaps | Separate body, yield/return publication and startup costs |
| Later | Application/message scaling and part of the wider basket remain unqualified | Useful numeric scaling control and current coverage limits | Retain them as acceptance obligations; do not confuse contention with independent work |

### P0: an ordinary synchronous operation needs an inexpensive completion

The earlier append and counter captures isolate small operations whose useful
results need little construction. The append row now takes a singleton proper
list with nil RHS and the selected BIF returns its original root directly;
the older caller profile's yielding setup and source retirement do not describe
that current BIF path. The counter still validates its handle and makes one
observable atomic update. Neither operation justifies work proportional to the
existing graph. The current counter evidence and the append entry refusal below
show that compact storage alone does not make these operations inexpensive.

The newer current source counter profile confirms that ordinary
`counters:add/3` already uses the inline non-tail `CallExt` route. The dispatcher
prepares an inline request, invokes the selected BIF under
`ProcessTermContext::with_term_read_loan`, and can complete its prepared `ok`
result directly. Scheduler installation is for declined, pending or other
non-direct outcomes; it is not on the sampled successful counter path. Generic
X-prefix preparation is 0.74% inclusive and 0.41% self in that diagnostic, so
moving this successful call from scheduler installation into inline dispatch
is not an open optimization. The larger question is which proof and effect
boundaries remain necessary across the complete synchronous operation. See the
[current BIF caller capture](runs/c1-c3-broader-runtime-2026-10-11.md#current-ordinary-bif-callers-2026-10-12).
This local direct completion does not qualify the broader scoped redesign of
proof and effect boundaries, which remains open.

**Question:** beyond the current inline path that completes directly, which
parts of synchronous admission, argument qualification, result preparation and
retirement are necessary before an operation knows it will suspend, grow or
escape? Inspect one complete successful operation under the already qualified
original lender. Keep the older append source-retirement profile separate from
the direct singleton BIF and from counter settlement's same-loan completion.

**Likely design consequence:** an ordinary success should validate the
touched arguments, execute once and publish its small/root result through the
original owner. Broader retained state and retirement should be selected when
their contract requires them. Preserve exact roots, reductions, exceptions,
async escape, finalizer timing and fresh lifecycle checks at actual exits.
Replacing carrier allocations alone leaves the transaction topology intact.

**Stop condition:** use the cheap append and counter rows to establish that
the complete transaction becomes inexpensive, then check a real compiler or
message consumer. Do not add a bespoke fast result variant that leaves the
ordinary operation path unchanged or predict the gain from summed samples.

**Bounded cut under evaluation:** limit the path to non-tail `CallExt`
stateless BIFs. Keep `CallExtOnly` on its existing tail-return and
frame-retirement path.
Retain the existing pre-effect admission and original `ProcessTermContext`,
but defer copying X-prefix arguments into persistent cohort storage. Before
callback entry, reserve the owner and cleanup seat, destination, and exact-arity
argument buffer. During the callback, the current X registers remain the moving
roots: `BifArgs` exposes read-only lexical visitors, `NativeCall` stages effects
and outcomes, and collection or scheduling cannot run until dispatch returns.
Finish plain synchronous terminals with no retained pins or pending retirement
directly in that loan. A `ReturnArgument` may still name a heap graph; its X
source remains the moving root until the destination write. For every other
outcome, copy the then-current X prefix into the reserved buffer and promote the
already-admitted owner before any scheduler or collection boundary. This keeps
one callback and one custody owner while avoiding persistent argument roots for
the direct result. Reuse the existing vacant argument storage; do not add a
second pool or runtime selector.

The cut is valid only if promotion cannot allocate or fail after callback
effects, and if all later consumers resolve promoted arguments through the
same GC-rewritable cohort. Preserve trace, ordered interception and breakpoint
checks before effect selection; preserve the selected BIF table debit and
`NativeCall` extra reductions exactly once. A pre-effect refusal leaves the
original source and debit phase for ordinary dispatch. Direct completion must
commit the `CallExt` source debit exactly once. If canonical settlement for a
promoted terminal refuses after callback, retain that terminal, leave the
source opcode debit unpaid, and retry at the same instruction without invoking
the callback again. Debugger interception remains before effect selection; the
inline holder carries no post-callback line-breakpoint verdict. Exception,
trap, yielding, build, pin-bearing, and other retained outcomes keep canonical
settlement and finalizer ordering.

The focused route law verifies the pinned BEAM lowering, selected BIF handler
and outcome, and entry through the real slot with matching module owner,
process heap and VM registries. The `call_ext_append_probe` fixture verifies
that pinned OTP lowers `append/2` through non-tail
`CallExt` to `erlang:'++'/2`, while `append_tail/2` uses ineligible
`CallExtOnly`. With nil and an atom as arguments, selected `++/2` returns its
original second argument synchronously. The law exercises `Dispatcher::run_slot`
and checks one inline invocation, one direct completion, the returned original
argument and the three source reductions. This route check does not prove
root promotion; the following law covers the holder movement boundary.

The promoted-build law enters `list_to_tuple_selected:convert/1` and requires
the actual `ReturnPreparedBuild` result. It rebuilds the pending result through
the canonical term-tail inventory path with `execution_root_counts` and
`Process::visit_execution_roots_mut`, including both X0 and the published BIF
holder argument. Both roots visibly change before `finish` installs the result.
The next real dispatcher slot consumes the terminal without another callback;
the law checks the `{value, Tuple}` shape and the three CallExt, BIF, and Return
reductions. This is owner-replacement relocation through the complete
interpreter root prefix, not a GC event. The isolated interpreter process has
no scheduler-owned message roots, so the law does not establish their
participation in a scheduler collection.

**Proof and stop condition:** the interpreter-level promoted-result law covers
holder argument movement, result shape, exact callback count, replay count, and
this fixture's debit. Scheduler-owned roots and an actual scheduler collection
remain outside that law. Keep the cut only if admission and promotion failures
remain exact and the complete append improvement repeats beyond run spread.
Compare the maintained append row against the nearest normal product, with
counters as a non-regression control. Reject the cut if the debit/retry join
cannot be made exact, promotion can fail after effect, or the complete workload
does not improve beyond measurement spread.

**Bounded diagnostic result:** three interleaved pairs of the existing
five-million-call `callext_bif` row passed its pinned OTP answer check. The
candidate is an ordinary default-feature release with direct synchronous
non-tail `CallExt` completion; the baseline is the nearest retained ordinary product
before that cut. Both binaries, hashes, commands, and raw output remain in the
external recovery freeze. DREAM total task-clock medians were 6.870320 seconds
for baseline and 5.398030 seconds for candidate, a 21.4% reduction. The three
paired reductions were 21.3%, 22.1%, and 21.4%. Boot-subtracted task-clock
medians were 6.780350 and 5.307620 seconds. Net instructions fell from
92.594B to 75.620B and net cycles from 34.780B to 27.273B. CPU 2 was pinned
but not isolated; each displayed row is the `perf stat` average of three
repetitions. OTP task-clock was 75% to 95% boot time for this diagnostic row,
so it is not a reliable CPU denominator here. This repeated complete-operation
gain supports retaining the local cut with its focused settlement proof;
the overall recovery goal remains open.

The maintained 200M `callext_bif` row also passed the exact pinned OTP answer
check in one matched pair. DREAM total/net task-clock was 274.149610/274.059040
seconds for baseline and 215.715410/215.623440 seconds for candidate, a
21.31%/21.32% reduction. The contemporaneous OTP total/net task-clock was
1.374660/1.272560 seconds for baseline and 1.375630/1.277590 seconds for
candidate, with a 7% boot share on both rows. DREAM/OTP total/net CPU ratios
fell from 199.43/215.36 to 156.81/168.77. This one-repeat pair agrees with
the diagnostic direction but does not estimate run variance. It supports the
local CallExt cut only; the remaining basket and overall recovery goal remain
open.

### P0: semantic safety is expressed at too many possible boundaries

The predecessor compares existing borrowed terms directly. Current compound
comparison establishes an instruction barrier, retained operand roles and
bounded semantic state. Each traversal projects words into qualified semantic
scalars/object loci and checks publication/owner identity as required by the
current reader interface. These are borrowed views; this does not imply rich
value allocation on every projection. Workspace buffers are reused.

A complete comparison can clear its holder/barrier and continue in the same
loan. `release_completed_lexical_semantic_read` releases its allowance while
reductions remain. Unfinished work, capacity service or publication changes
can instead end the slot, restore the owner, nominate semantic service and
later claim the resident again. Map lookup/update have separate retained
drivers; their successful outcomes can also continue in the same loan.

Bounded work, exact reduction accounting, suspension roots and malformed
payload rejection are required. For the inspected ETF exact-equality path, the
term layer reuses one reader and parent projection cache within an invocation;
each external resume reacquires and requalifies roots after possible
collection. The attempted scalar-cons span had no safe cursor reuse across a
yielding slice under the existing root contract. This does not explain all
compound-comparison cost.

Current ETF callers make the compound-equality boundary a material target
without maps, dominant GC or imported-result replacement. Its BIF continuation
asks for 64 semantic work units per resume; pending work returns a yielding
step. Codec continuations have their own chunk limits. Scheduler trace, clock,
route and service processing surround these bounded resumes. The useful
traversal and its repeated qualification must remain distinct from the
frequency of this surrounding work.

This source review tested only exact ETF equality over scalar-headed cons
spans. Compiler map/equality callers and complete service frequency remain
unresolved by this bounded finding.

**Movement constraint:** an ETF scalar-cons span cannot retain an interior
`Resident` tail locus across a yielding slice. The holder may be collected
between resumptions: GC rewrites retained root roles and refreshes semantic
state. The attempted candidate's refresh branch cleared continuation whenever
it contained publication-relative resident loci. Repeating collection after
each pending slice therefore restarted comparison from the original roots and
could prevent a long comparison from completing. The generic path admits
descendant roots into the holder inventory, so collection rewrites those
cursors and traversal advances. Reusing that admission for every span tail
gives back the per-cell root setup; preserving stable cursor roles would need
a mutable-root handoff that this interface does not provide. The source-only
span candidate was rejected on this reachable progress failure, before any
full-row gain was established.

**Review outcome:** keep the generic rooted traversal for ETF scalar-cons
equality. The candidate could restart from the original roots if collection
followed each pending slice; it did not establish a whole-row gain. Compiler
map/equality callers and service frequency remain unresolved.

The repeated-resume source check found no growing role-prefix scan to remove.
`lexical_root_scan_identity` reads the current owner stamp in constant time;
new resident roles are canonicalized incrementally. The only pass over all
retained roles is the explicit post-collection identity refresh, which must
rebuild raw object keys after movement. The scheduler's
[`drive_running_yielding_semantic_pair`](../../crates/dreamvm-sched/src/process_kernel/yielding.rs)
keeps one `RegionSetSemanticPairLoan` around its bounded slice through
[`with_yielding_semantic_pair_loan`](../../crates/dreamvm-term/src/execution_word/region_set/storage/semantic_pair.rs).
Each advance and nonmoving descendant-root fulfillment requalifies fresh root
views through the same immutable source and projection cache; those views end
before the holder root vector grows. When budget remains, a fulfilled root
returns to advance without reopening the source. The loan ends when `Pending`
returns, so it does not cross a scheduler yield or collection. After
collection, roots and publication-relative identities are refreshed, and the
next external resume opens a new loan. Direct interpreter comparison now
likewise retains one reader through synchronous descendant-root service,
preserving lexical capability checks and the cumulative slot admission bound.
The normal-release paired Mix screen measures 3.23 percent lower rebuild CPU
and 1.39 percent lower no-op CPU against its immediate predecessor, with lower
instruction counts. This is a useful operation-boundary improvement, not
recovery of the historical ceiling or attribution of all comparison cost.
See the [measured screen](runs/c1-c3-broader-runtime-2026-10-11.md).

Completed comparison roles also retain the identity needed for DAG memoization.
The pair table records `Active` and `Done` object-locus pairs; rooted resident
loci name holder slot ordinals. Recycling a completed slot while retaining its
memo key can identify a different object pair. After collection, the current
workspace rebuilds identities from those retained roots. An active-frontier-only
algorithm would release completed roots but lose `Done` reuse, potentially
re-expanding shared DAGs. It still needs child qualification and admission.
This is no supported optimization of the attributed child-processing cost;
postcollection refresh itself has no materiality evidence. Preserving memo
reuse with fewer roots would require a separately justified relocation or
identity contract. A yielding-pair-only change would also miss the separate
holder used by `shared_selected_equality`.

**Bounded phase result:** the strict one-iteration `run/1` oracle returned
`{85316,2588744882,true}` on DREAM and pinned OTP. Three-repeat `+S1` phase
rows at 500 iterations returned `{85316,500,true}` for both encoder and
decoder. The decoder includes one setup encode. It is a material separate
operation in the phase counter row, but the earlier 8.99-percent inclusive
codec share combines encoding, decoding and result-plan construction. The
phase checks only verify the encoder's size and ETF prefix, or the decoder's
top-level shape; they do not replace the strict CRC and equality oracle. Exact
counter and raw task-clock qualifications are in the
[performance status](status.md).

A focused `decode_only(500)` frame-pointer capture returned the same phase
answer with 4,000 samples and no loss. Its older runtime places 29.35 percent
inclusive in the ETF continuation, including 14.44 percent in recipe planning
and build and 6.61 percent in the ETF decode session. A root-inventory GC
branch accounts for 34.13 percent inclusive. These nested shares are not
additive. The selected `binary_to_term` continuation and ETF parser are
unchanged, but the captured term-storage build predates the current source.
The profile does not expose a separate `copy_binary_window` branch and cannot
qualify current build or GC cost. It does not select a copy optimization. The
historical full ETF row is 469.923 billion current instructions versus 12.773
billion pre-arc; the phase measurement does not predict recovery of that gap.
See the [full ETF campaign](runs/c1-c3-broader-runtime-2026-10-11.md#etf-full-authored-row).

**Stop condition:** keep the rejected cursor cut closed without a holder-root
law proving progress when collection follows each pending slice. Keep broader
compiler semantic and service costs open.

The selected bounded interface lends the existing collector-visible semantic
root vector exclusively to the term operation for one current work slice.
It qualifies the holder, generation, purpose and seed root IDs once under that
borrow, then resolves descendant needs and binds their ordinals inside the
operation. This removes repeated interpreter prepare, slot-lending and finish
handoffs. Exact child projection and payload checks remain. The root vector,
Active/Done memo and post-collection identity refresh remain the canonical
authorities. The borrow ends before Pending, current work receipts and the
pair-to-single capacity fallback are preserved, and an incomplete child
transaction rolls back on failure.

The unchanged full ETF row improved by a median 5.25 percent in whole-command
task-clock over three interleaved pairs. Net instructions fell 2.78 percent
and net cycles fell 5.46 percent. The affected Plug+Bandit Mix screen was
neutral: median rebuild task-clock fell 0.23 percent and no-op fell 0.29
percent. This is a reviewed simplification with a modest local result and no
material Mix regression. It does not recover the broader structural gap or
establish a general semantic performance win. Retain the root-bank interface
without further tuning from these measurements. The focused laws cover
capacity downgrade, distinct-child rebinding after collection, semantic
receipts, real comparison and pinned OTP equality. Exact source, binary,
paired values and review limits are in the [run record](runs/c1-c3-broader-runtime-2026-10-11.md#bounded-semantic-pair-root-bank-screen-2026-10-12).

Sources: [`ProcessImpl` semantic consumers](../../crates/dreamvm-interp/src/lib.rs)
(`shared_selected_semantic_pair`, `release_completed_lexical_semantic_read`,
running map consumers), [`storage/semantic_source.rs` semantic sources](../../crates/dreamvm-term/src/execution_word/region_set/storage/semantic_source.rs),
the [GC holder-root refresh](../../crates/dreamvm-gc/src/heap/collection.rs), and
[scheduler settlement](../../crates/dreamvm-sched/src/run_loop/mod.rs). The
codec boundary is implemented by
[`term_to_binary.rs`](../../crates/dreamvm-bif-erlang/src/term_to_binary.rs),
[`dreamvm-etf`](../../docs/crates/dreamvm-etf.md), the existing
[`subsys_etf` fixture](../../crates/dreamvm-test-fixtures/sources/subsys_etf.erl),
and [`subsystem harness`](../../scripts/perf-subsystems.sh).

### P0: complete generated regions need handles, calls and effects

The historical counter loop keeps its handle in Y slots, performs a checked
external update and stays in a native tail backedge. Its fallible arithmetic
guard precedes the observable update, avoiding effect replay on fallback.
The five-million-call append fixture makes one `call_ext erlang:'++'/2` per
self-tail iteration with a single-cell accumulator and nil RHS. The current
[`++/2` BIF](../../crates/dreamvm-bif-erlang/src/stdlib.rs) validates that
one-cell proper list and returns the same root directly. The frozen
post-singleton row in the [performance status](status.md) is still about 247
times its pre-arc row, but the [earlier frame-pointer profile](runs/c1-c3-broader-runtime-2026-10-11.md#earlier-append-caller-capture)
predates this direct return and does not predict the current row's caller
shares.

That fixture refuses before entering the selected integer body: its list
accumulator is in X1, while [`NativeIntegerSlot`](../../crates/dreamvm-interp/src/selected_native_entry.rs)
admits only Small, Nil, and NonValue, and [fresh integer entry](../../crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs)
requires every live X argument to be Small. The selected
[integer provider](../../crates/dreamvm-jit-cranelift/src/compiler/integer_text_provider.rs)
lowers the integer body only. It therefore does not deopt once per append
from generated code; it remains on the bytecode path from entry. The general
[static compiler's older nil-RHS append helpers](../../crates/dreamvm-jit-cranelift/src/compiler.rs)
are not the selected production integer provider. The surviving scoped
term-control path has a generic non-tail `CallExt` route through the original
Dispatcher. Its focused zero-slot real-fixture law returns `complete` with one
term invocation, one completed `CallExt`, one user `CallExt` handoff and two
`CallExt` opcode debits. The law does not assert zero-frame counters. This
qualifies bounded completion and after-effect handoff for this fixture.
`scoped-term-control-jit` remains default-off.

The retained bounded loop law enters `run/2` through `call_run/2`, executes
three append calls in one generated invocation, checks the exact accumulator
and each `CallExt` source debit, and verifies a native guard failure reaches
`function_clause`. This qualifies the bounded no-collection, no-suspension run
and its guard-failure handoff, but not the maintained long-running CPU row.

The rejected grouped-span trial did not qualify stopping and resuming at an
interior member. Its `callext_bif_loop` spans covered `Allocate`, `Move`, and
`Deallocate`, each with zero `StandardCost` debit. Every member still reached
its poll path, but those zero debits could not exhaust the `LatencyPolicy`
reduction budget. Debit-bearing `CallExt` and `CallOnly` sites were outside the
spans. No existing deterministic test control could place the budget boundary
inside a span. Static source-order and per-member resume checks did not
establish runtime interior yield/resume, collection, or suspension behavior.
No grouped operation spans are implemented in the current source.

The same-source five-million counter row is much slower. In the first
screen, the candidate took 3.25 times the ordinary task-clock. After the
binding-polarity repair, the rejected candidate regressed median paired
whole-command task-clock by +211.45%, or 3.11 times ordinary. Net task-clock,
instructions, and cycles also regressed. The exact pair results are in the
[performance record](runs/c1-c3-broader-runtime-2026-10-11.md#grouped-operation-and-source-binding-screen-2026-10-11).
The maintained 200-million row was not run. No profile attributes a fraction
of the measured whole-row regression to any individual helper, and neither
screen supports promotion.

The surviving generic term-control implementation has a call chain: an
operation body calls a local thunk, then the runtime helper. Its
[lender](../../crates/dreamvm-interp/src/selected_native_term_control.rs)
qualifies each source; the runtime helper rechecks the original instruction
and debit before canonical `dispatch_instr` in
[`selected_native_entry.rs`](../../crates/dreamvm-interp/src/selected_native_entry.rs).
This generic path remains private behind the default-off feature. The rejected
grouped candidate added to it but did not remove canonical per-operation
dispatch. This source-observed call chain is not a measured explanation of
either regression.

#### Rejected mixed scalar and canonical CallExt region

[ADR 0055](../decisions/0055-mixed-scalar-canonical-callext-regions.md) rejects
the ABI 3.3 candidate after its full counter CPU screen. Its original
contract targeted the existing mixed source shape in
`callext_bif_loop:run/2` and `subsys_counters:add_loop/2`: generated Small
control and decrement work, compound values in canonical X/Y, one canonical
CallExt per iteration, and an exact same-function tail edge. The candidate
must execute that whole region under the original RunLease. A loop that
returns through the interpreter for each iteration or merely replaces the
per-site thunk while retaining the same callback boundary is not the proposed
cut.

The generated body may retain only proven Small values in SSA. It must
synchronize them to original physical slots before callbacks and exits. The
source plan proves initialization, X/Y coordinates, physical Allocate/Move/
Deallocate transitions and the exact tail backedge. Every original source
keeps its debit, poll, step bound, latency and allocation-pressure behavior.
CallExt still uses the original Dispatcher for target selection, trace,
interception, breakpoint, generation and post-call owner checks. Only an exact
Completed successor can continue the same generated invocation. Pending,
yield, signal, deopt, epoch change and terminal results exit once through
original custody. Unsupported work refuses before effects; a completed BIF is
never replayed after settlement refusal.

The current stateless BIF path already creates one `BifArgs` for cost and
body, and `stateless_vacant` already supplies reusable allocation-only call
storage. The selected additional cut is a generic immutable term-reader loan
over that BIF's `BifCostFn` and selected body callback, reading the original
live X arguments. It ends before settlement, result installation, full
dispatch postlude, collection or handoff. It copies no argument words and
adds no owner ledger. This is a structural hypothesis; existing whole-row
profiles do not isolate the current reader opens or attribute a likely gain
to this boundary. The failed mixed screen bundled the term product and does
not establish a standalone whole-row gain for the reader loan.

The retained three-iteration law proves result, CallExt debit and guard
failure, but not generated activity on maintained rows, moving X/Y roots,
collection, suspension, once-only effect custody or a compound Y-root. The
scoped ABI 3.0 five-million counter row regressed paired task-clock by
225.25%; its later grouped-operation and source-binding trial regressed by
211.45% ([first screen](runs/c1-c3-broader-runtime-2026-10-11.md#scoped-term-control-loop-screen-2026-10-11),
[grouped screen](runs/c1-c3-broader-runtime-2026-10-11.md#grouped-operation-and-source-binding-screen-2026-10-11)).
The separate ABI 3.1 maintained counter row improved task-clock by about
2.2% and did not establish generated activity on the full row. ABI 3.2 failed at the X1-to-Y0 move before observing a selected
`counters:add/3` call and has no CPU result. None qualifies or estimates this
distinct proposal. Reuse the existing real fixtures, pinned-OTP oracles and
complete-row harness. Require actual activity, physical frame/root,
exact-successor and once-only handoff proof, then a paired CPU comparison on
the target rows with no affected regression, judged per
`docs/stewardship/performance.md`.

The ABI 3.3 short and cold long-loop laws now pass, including physical frame
use, exact counter results and retirement before budget reentry. The release
screen instead regresses whole-command four-scheduler CPU by 54.52 percent
and instructions by 93.47 percent. The direct feature bundles ABI 3.0 and
ABI 3.3, so those metrics cannot isolate the new product. One profile confirms
mixed helpers are active and exposes repeated Small-shadow projection and
canonical operation dispatch. The decrement still uses canonical `GcBif2`;
frame operations, compound moves and the tail edge also retain callbacks.
Each successful callback materializes and reprojects shadows through qualified
process contexts. Compound projection reopens a lightweight lexical source
for selected-object proof; it does not rebuild the owning heap or its cold
directory. More native control therefore has not removed the complete
operation boundary. Reject and delete this candidate under its stop rule.
Use these facts to redesign the borrowed operation interface before another
coverage extension. The [failed screen](runs/c1-c3-broader-runtime-2026-10-11.md#mixed-counter-loop-first-cpu-screen-2026-10-12)
owns the measurements and limits. The broader performance goal remains open.

The next investigation should prove one original Dispatcher loan can carry a
source cursor and proven Small values across pure operations, with generated
arithmetic and same-entry control instead of per-source canonical callbacks.
It must establish which frame and move transitions can be batched safely,
including original allocation/refusal behavior. The original physical register
and root inventory remains the only term authority. A cursor or logical frame
cannot become another term bank; every effect, GC, trace, poll failure and exit
must first publish the exact source frame and paid phase. Retire scalar control
on non-Completed outcomes rather than attempt to resume it later.

No lexical heap view may survive a mutable Dispatcher or BIF callback. The
existing HRTB borrower permits scoped projection, not a retained process term
context. Entry and validated effect successors may project the needed Small
slots through one ephemeral owner view; unmodified compound slots need no new
Small projection without an explicit reason. Reacquire after effects only
under the same qualified owner. Hoist immutable source facts, while retaining
the exact dynamic owner, generation, successor and once-only effect gates.

The complete borrowed-loop contract in
[ADR 0056](../decisions/0056-complete-borrowed-native-loops.md) was evaluated
behind the direct `borrowed-loop-jit` feature, without activating the older
ABI 3.0 experiment. Its real counter row improved at both scheduler counts
(14.84% at +S1, 23.28% at +S4), but the candidate was rejected under a
since-removed 20 percent threshold; it is open for re-evaluation. The bounded profile found runtime self samples but no usable
caller chains. Source and direct feature deletion is complete. The exact paired results and profile limits are in the
[run record](runs/c1-c3-broader-runtime-2026-10-11.md#complete-borrowed-loop-candidate-screen-2026-10-12).
Do not treat the design contract, focused law or partial CPU improvement as
promotion or a reason to continue tuning this candidate.

#### Current prepared-BIF loop evaluation

[ADR 0057](../decisions/0057-prepared-bif-effects-in-native-loops.md) records
a distinct, default-off evaluation behind the direct
`prepared-effect-loop-jit` feature. **Question:** can a once-bound BIF-owned
capability remove repeated generic argument projection and operation setup at
each `CallExt`, while the generated scalar body runs the proven pure source
steps? The original dispatcher still performs each dynamic `CallExt`, BIF
cost and postlude. The original owner retains frame/root publication and
retirement; generated source debits follow its sealed instruction order.
The cold scheduler law observes native entry and a prepared effect, but
completion and yield/resume qualification remain open. No CPU result is
established yet. The law must
prove generated activity, continuous canonical Ref custody through physical
frame and tail transitions, and capability retirement before every root or
owner handoff, with exact per-call effects and no replay across budget resume.
A paired counter S1 comparison against the ordinary parent, with no material
S4 or append regression, is only this local candidate check; it does not close the broader pre-arc or pinned-OTP ceiling.
The rejected ADR 0056 implementation and feature remain deleted.

### P1: construction and import lack a uniform inexpensive success path

The predecessor constructs ordinary cons/tuple values and shares already
owned results. Current construction plans shape, storage, aliases, accounting
and publication. Fitting cons, tuple, Float and supported imported tuple/cons
results now append without relocation. Those corrections are real.

Other paths still have broader cost:

- `LiveB5Source::open` reconstructs and allocates the complete cold-record
  directory. Import/replacement callers use it. Ordinary fitting term-tail
  construction and lexical readers use `open_region_set_detach`, which avoids
  that reconstruction.
- Single Fragment import checks every unused young-capacity slot before
  append selection and copies the retained root vector. Fitting append avoids
  moving the owner, but its preparation can still depend on owner capacity.
- Unsupported output shapes can select replacement even when capacity fits.
  Replacement initializes storage, rewrites existing words and validates
  combined retained/exported reachability. Its work depends on existing owner
  contents, not only the new result.
- Replacement/collection reachability initializes marks proportional to
  young, old and cold extents and reserves traversal storage. Eligible
  nonmoving single and multi imports do not universally pay that traversal.

This exposes a potential algorithmic ceiling: repeated small results can
trigger repeated work over an increasingly large owner. Compact words reduce
the bytes of that work; they do not remove its dependence on existing state.
Actual application admission and GC behavior determine how often it occurs.

The original current rebuild profile has 6.84 percent self samples in word rewriting.
An older caller profile had 26.97 percent, before later append/Float cuts.
That historical percentage must not be used as current dominance. The combined
Float/send/trace correction reduced rebuild by 30.94 percent against its
preceding campaign; it did not isolate Float's contribution. The recent
stable-merge correction established no useful compiler gain.

An earlier frame-pointer profile reported rewriting at 6.72 percent self,
multi-import installation at 6.75 percent inclusive, and preparation at 6.05
percent within it. Its executable and source identity were not retained with
the result, so those caller shares are historical leads, not current-source
attribution.

A one-shot profile of the ordinary direct CallExt completion binary rebuilt
the existing Plug+Bandit fixture on CPU 2 with one scheduler. It compiled the
expected two application modules and produced the same artifact-name set as
the pinned-OTP build. The
term storage and scheduler import code matched the checkout; a later
`ProcessTermContext` helper addition was outside this importer route. Across
40,664 cycle samples with no lost samples, `LiveB5Source::rewrite_execution_word`
accounted for 3.93 percent self and
`RegionSetOwner::prepare_multi_fragment_heap_copy` for 1.47 percent self.
`start_or_resume_lexical_semantic_sources_inner` accounted for 1.32 percent,
and `with_owner_term_ref` for 1.16 percent. A repeat with
`--user-callchains` still recovered no caller frames. A raw
`rewrite_execution_word` sample contains user registers and an 8 KiB user-stack
payload. The executable's `.eh_frame` has FDEs spanning the full ranges of the
sampled `Dispatcher::dispatch_instr`, `rewrite_execution_word`,
`prepare_multi_fragment_heap_copy` and
`start_or_resume_lexical_semantic_sources_inner` functions. The absent caller
attribution therefore remains unexplained: the recordings cannot assign these
costs to an exact caller or establish an inclusive import share. The
raw-address libc rows and unknown kernel rows are unresolved symbols, not
evidence of allocation or copying. Capture details and raw data remain outside
Git.

A bounded three-round Mix comparison also rejected the lazy full-plan term
storage cut as a useful complete-operation optimization. On CPU 2, rebuild
medians were 40.127 and 40.109 seconds, and no-op medians were 4.168 and
4.152 seconds; the sample ranges overlap. The production delta was confined
to term storage. These rows do not justify further cold-directory tuning;
the exact sample and artifact-set checks are in the [current performance
record](status.md).

One concrete ETS route reaches the fused imported-result builder. A selected
lookup retains table rows as `OwnedTerm` roots, then wraps those roots in a
result list. The scheduler passes that cohort and plan through its existing
running `ProcessTermScope` to `install_prepared_imported_term_build_inner`.
For fitting Tuple/Cons source graphs without binary or other descriptor inputs,
the fused append branch can publish the list without adding cold descriptors.
`prepare_multi_fragment_heap_copy` first uses `LiveB5Source::open_region_set_detach`,
which reads the descriptor and direct layout without allocating the full cold
record plan. It selects the existing fused append branches before dropping
that view; the full `LiveB5Source::open` and replacement preparation occur only
after those branches decline. The current default frame-pointer Mix capture
places this module-literal installation at 0.99 percent inclusive, with
`prepare_multi_fragment_heap_copy` at 0.91 percent and
`initialize_relocated_direct_space` at 0.55 percent. Those nested shares do not
establish a substantial general construction/import cost in this row, and do
not justify another fitting recipe on their own.

**Question:** Which actual refusal or output boundaries make those writable,
file-return and ETS operations select replacement or broad import preparation?
Classify the substantial current callers. Distinguish real growth from
physically fitting unsupported shapes, and required graph copying from
metadata preparation. Extend attribution only where the current recording
cannot answer that specific question.

**Likely design consequence:** a qualified nonmoving result should have work
related primarily to its new/touched objects. Full owner/root reconstruction
belongs where relocation or suspension actually requires it. If the
coallocated layout forces substantial existing-state work during otherwise
ordinary fitting writes, revisit that layout within the sole-owner contract.

**Stop condition:** do not add another fitting recipe unless its real caller
accounts for material current work. If preparation/replacement is small, move
to semantic execution rather than extending the old replacement diagnosis.

Sources: [`storage.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)
and [`storage/owner_fragment.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage/owner_fragment.rs)
(`LiveB5Source`, `prepare_term_build_candidate`, `prepare_fragment_heap_copy`,
`prepare_multi_fragment_heap_copy`, `prepare_direct_fragment_tail`,
`try_install_prepared_term_tail`, `trace_b5_reachability`) and
[`ProcessHeap`](../../crates/dreamvm-gc/src/heap.rs)
(`prepare_fragment_root_install`, `install_prepared_mailbox_cohort`).

### Addressed P1: code-publication snapshot copying

Historical no-op and full-boot caller profiles found repeated copying of the
existing dispatch, export, function and ETF collections while preparing code
publication. That source-level mechanism has since changed. Current
`ModuleDispatchTable` snapshots share unchanged hash buckets and copy only
buckets touched by an addition or replacement. The publication snapshot also
clones Arc-backed entry sets, then publishes the complete prepared successor
and advances the code-load epoch. The one-authority publication and failure
atomicity contract remains intact.

This addresses the specific repeated full-collection-copy finding. It does not
establish a whole-operation performance gain or explain the current Mix gap:
the integrated release rows do not isolate current bucket preparation from
other compiler and startup work. Keep the gap unresolved unless a current
caller profile identifies this changed-bucket path as material.

Sources: [`ModuleDispatchTable`](../../crates/dreamvm-interp/src/lib.rs)
(`try_insert_modules`) and
[`module_registry.rs`](../../crates/dreamvm-sched/src/module_registry.rs)
(`ModulePublicationSnapshot`, `publish_code`).

### P2: measure the bounded term admission path

Exact artifact identity, generation checks, bounded resource use and build
terminal custody are required. Neither a full artifact search nor expiry
compaction on every untracked call is required by those contracts.

The existing service now uses the bounded 32-row rotating expiry check and
compacts the occupied prefix only after that slice finds an expired generation.
Term readiness returns before cold-row lookup when the authoritative term
directory is empty. With entries present, an exact-generation
`NoDefinitions` row skips the term-head search. `Observing` is not a negative
artifact proof because its weak row can expire and be recreated while the
artifact remains owned; other states keep the exact readiness lookup. Term
observation skips the source-wide negative check that applies only to Integer
ABI 2.0.

**Current boundary:** retain bounded expiry reclamation, exact negative and
ready checks, and the complete canonical artifact and activation check at
positive admission. Do not infer a new index or authority from the pre-cut
profile. The bounded post-cut paired Mix screen is complete in the [broader
runtime record](runs/c1-c3-broader-runtime-2026-10-11.md#cold-term-refusal-readiness-screen-2026-10-12).
Its median rebuild and no-op task-clock changes were -0.59% and -1.01%. This
is a small design-only result, with no meaningful speedup and no evidence that
the generated regions are profitable.

**Stop condition:** do not expand this bounded admission change into an
ordinary integer optimization based on the small Mix result. This screen
contains rebuild and no-op rows only; it does not resolve the larger ordinary
runtime gap or qualify native execution. Generated-region promotion retains
its separate acceptance evidence.

### P2: some semantic algorithms lose amortization as well

There are concrete differences beyond operation handoff:

- Structural equality/order of nonidentical Hybrid maps, including maps
  nested inside compound keys, prepares an `Ordered` schedule. It discovers
  base/overlay entries and sorts through binary insertion comparisons followed
  by `rotate_right` of the intervening schedule entries. That gives
  O(n log n) key comparisons but worst-case O(n squared) entry movement,
  before accounting for the cost of comparing compound keys.
- These schedules belong to the semantic operation and are dropped by
  `PreparedMapUpdateCandidateSemanticWorkspace::clear`. A subsequent
  comparison can reconstruct them. The predecessor's immutable HAMT storage
  shares a canonical key-order schedule through `OnceLock` when key order is
  stable. The earlier stable-merge construction correction does not change
  this separate semantic schedule.
- Current resident flat-map membership/GetMapElements compares successive
  keys from candidate zero. The predecessor first attempts validated binary
  search, then exact-equality fallback for misses or stale order. This changes
  ordinary successful lookup from logarithmic search to a bounded linear
  scan. The small-map limit makes this a limited multiplier, not a plausible
  explanation of the full gap by itself.
- Descendants acquire canonical resident roles and pair-visit bookkeeping.
  Parent/child descriptor projection can repeat along a traversed edge.
  Reused workspace and hashed pair visits already avoid some feared costs;
  there is no demonstrated allocation per node or linear pair-visit search.

Ordinary outer resident HAMT lookup correctly uses exact hash routes and
collision equality. The ordered-schedule issue concerns structural map
comparison and nested composite keys, not a universal linear HAMT lookup.
Identical resident objects also short-circuit. These bounds matter when
matching the mechanism to actual compiler work.

**Question:** Does the compiler repeatedly compare/order nonidentical Hybrid
maps or compound map keys large enough for repeated schedule preparation to
matter? Attribute that existing path and its logical map sizes in the bounded
compiler investigation. This is a sharper question than treating every map
operation as equivalent or tuning individual projection checks first.

The bounded Plug+Bandit rebuild compiles two fixture modules. Its diagnostic
frame-pointer profile puts 5.22 percent inclusive under `selected_equality`,
but does not isolate Hybrid schedule construction or report logical map sizes.
The map-update and GetMapElements shares combine multiple purposes. In the
resident path, ordinary outer HAMT membership/GetMapElements uses
`UnorderedHash`; only nested compound keys can require an ordered child
schedule. Pinned OTP 29.0.5 compiler source has a plausible caller in
`beam_ssa_type:simplify/3`: its `=:=` case calls `beam_types:meet/2`, whose
`meet(T, T)` clause compares the complete type term. `#t_map` holds only
super-key and super-value types, while `#t_tuple.elements` is capped at twelve
entries; only a wide `#t_record.type` map could cross the Hybrid threshold in
these type shapes. The two fixture modules contain no wide record. This
candidate path does not establish repeated large Hybrid ordering in the
maintained compiler row, and the profile gives no FlatMap size attribution.
Keep broader semantic costs unresolved; these rows do not support an ordering
rewrite or a general cache.

Source inspection also rules out treating late publication as an allocation
removal for GetMapElements. The interpreter's
[`selected_get_map_elements`](../../crates/dreamvm-interp/src/lib.rs) builds
and boxes the operand, key, root, and destination buffers before
publishing its resident holder; the dispatcher then runs the existing
settlement driver against that holder. The driver owns semantic progress and
the prepared selection, while the adjacent map-update path retains a
`NeedsInventory` point in its original holder. A separate local driver would
duplicate this selection and handoff custody. Avoiding the buffers would
require changing that complete operation boundary, not just delaying holder
publication. Inline buffers would enlarge every `ProcessImpl`, and the
combined profile attribution does not establish a case for that layout. This
source finding leaves the broader map semantic cost question open.

**Conditional design consequence:** if later evidence finds the path material,
amortize stable ordered schedules within the original immutable map owner or
change their ordering algorithm. Exact dynamic identity ordering,
owner/publication qualification and suspension must remain valid. The
predecessor explicitly declines its cache when order is unstable; adding an
unconditional cache would lose that contract.

**Stop condition:** if the relevant comparisons are rare or small, stop this
hypothesis. Do not rewrite HAMT point lookup or add a general cache on the
strength of an unmeasured worst case.

Sources: [`storage.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)
and [`storage/map_update.rs`](../../crates/dreamvm-term/src/execution_word/region_set/storage/map_update.rs)
(`step_hybrid_schedule_order`, `PreparedMapUpdateCandidateSemanticWorkspace`,
ordered child-mode selection, `start_or_resume_routed_map_lookup`). Historical
`HamtMapStorage::canonical_order` and `flat_map_position` are available in the
benchmark-associated source under `dreamvm-term/src/term.rs` and
`dreamvm-interp/src/dispatch/maps.rs`.

### P2: the term JIT mostly generates control around interpreted operations

The current term body calls a local thunk per operation. The thunk indirectly
calls Rust, which contains panics, qualifies source/debit/poll/owner/IP, matches
the original instruction and invokes its canonical consumer. Grouped read
spans share some qualification. Other primitives still traverse individual
helper boundaries. The ABI deliberately gives generated code no term bank.

Each actual entry allocates a term continuation and opens its binding/lender.
`with_term_control_plan` calls `CompilerExecutionIr::bind` again. That scans
the module's functions and the retained IR's source-coordinate sequence,
despite the service already binding the immutable packet to the activated
module.
Its current runtime share is unmeasured, but its cost scales with function size
on entry/resume rather than useful instructions executed.

`CallOnly` always ends generated execution before the unpaid ordinary call.
Frames and backedges remain unsupported in this product. Original Pending
settlement is correct, but `finish_term_invocation` does not retain the term
continuation for that outcome. After Task completion it does not automatically
resume the generated suffix. Budget yield does retain the continuation.
Thus a function can pay admission/entry cost for a short guard prefix and
then perform the important call or materialization through ordinary execution.

Historical DREAM already used helpers for generic tagged-tuple/map tests.
However, its local leaf path ran in Dispatcher over the existing term bank,
used per-MFA compiled/negative HashMaps, and could retain qualified SCC calls
or enter already-compiled external targets. Actual historical Mix coverage is
not established, so it cannot explain the full current default gap by itself.

Pinned OTP likewise combines specialized generated paths with runtime helpers:
[BeamAsm](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/jit/x86/instr_common.cpp)
emits direct register/tag/capacity operations and uses generic comparison
helpers where needed. Its [equality implementation](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/utils.c)
traverses existing term structures. Helper presence alone does not determine
performance; the work performed between boundaries and at each helper matters.

**Question:** After cheap admission, does one hot compiler region remove enough
dispatch, qualification or repeated publication to repay native entry/helper
cost? Compare the actual supported paths of that region, including its calls
and Pending outcomes. A newly accepted opcode or passing invocation fixture
does not answer this question.

**Likely design consequence:** hoist immutable packet/module checks into the
existing exact binding, preserve a useful region across canonical consumers,
and choose a helper granularity that removes repeated work. A different private
product boundary may be necessary. Direct term access would require an explicit
qualified layout/lifetime contract; the current ABI does not supply it.

**Stop condition:** stop extending this product if one bounded region cannot
show a useful workload gain after admission correction. Redesign or remove the
experimental product. Do not build a coverage ladder around an unprofitable
operation interface.

Sources: [term emitter](../../crates/dreamvm-jit-cranelift/src/execution_word_lowering/term_control.rs),
[invocation helper](../../crates/dreamvm-jit-cranelift/src/execution_word_lowering/term_invocation.rs),
[canonical term lender](../../crates/dreamvm-interp/src/selected_native_term_control.rs),
[`CompilerExecutionIr::bind`](../../crates/dreamvm-ir/src/execution.rs),
and [native outcome consumer](../../crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs).

### P2: receiver ownership changes the cost of a message

The preceding runtime shares compound backing through owning terms. Slice 5b
deliberately copies detached compounds into the receiver heap. For eligible
PID sends, current execution already remains in Dispatcher and borrows the
stopped receiver through the complete transaction. It still discovers the
source graph, translates it into generic values/nodes/field buffers/placements,
prepares a tail stage, preadmits terminal and arrival custody, commits and
restores or enqueues the receiver.

The successful borrowed ring path traces the incoming message graph and checks
only the destination cells needed for that append. It does not scan or
initialize the receiver's unused young capacity or copy a retained root vector.
Those capacity and root-vector costs belong to single Fragment import, a
different path. This borrowed copy is shape-gated to nonliteral cons, tuple,
PID and reference graphs; unsupported shapes and capacity misses can fall back
through detached/Fragment delivery.

Removing Fragment backing therefore does not remove graph reconstruction.
Keeping a RunLease alive does not make the publication protocol small. The
gen_server alias reply is a separate ordered signal path with DOWN and alias
deactivation obligations; the ordinary PID-send improvement does not cover it.

**Question:** In one complete current hop, what are the costs of source
traversal, generic staging, actual graph copy, resident qualification and
arrival/terminal publication? Reuse the existing ring/gen_server workloads
and their historical interpreter controls. Their historical JIT-off results
change little, so JIT loss cannot explain the message regression.

**Likely design consequence:** if generic staging materially contributes,
simplify it while operating through the original qualified owners. If required
copying dominates, reopen the lifetime/copying policy. General attachment has
separate tracing, quiescence, retirement and density obligations under
[ADR 0049](../decisions/0049-coallocate-the-production-region-set.md).
It cannot be inferred from existing shared binary backing.

**Stop condition:** stop extending borrowed delivery lanes if protocol removal
has little current cost to remove. Reconsider the selected copying model when
its required work is the leading residual; do not restore the old owner as a
parallel runtime authority.

Eligible routes-disabled sends now prepare their final Inbox slot and receive
trace custody before graph-copy commit, then publish directly under the exact
stopped receiver loan. An absent arrival owner preserves older accepted work;
other receivers keep staged delivery. This deletes intermediate arrival
storage from the successful eligible operation without changing heap or
ordering authority. The fixed paired whole-command screen measures median
CPU reductions of 9.90% for ring and 1.76% for gen_server, with matching pinned
OTP answers and no measured regression. See the
[broader runtime record](runs/c1-c3-broader-runtime-2026-10-11.md).
These immediate-baseline gains do not establish historical recovery or cover
the alias reply path. Current rebuild caller attribution and profitable
complete native regions remain separate open priorities.

The [restored-runtime ring capture](runs/c1-c3-broader-runtime-2026-10-11.md#current-generic-ring-caller-capture)
narrows the copying question. The sampled vector-copy body accounts for about
13.5% of the recording's period. Its ancestry mostly implicates direct
successful send preparation; pending-send settlement accounts for only 0.11%
of that copy-body period. Matching assembly shows kilobyte-sized arrival
carriers around the eight-byte term word. Frame return boundaries do not
identify the cost of each individual copy or predict savings. Inspect complete
arrival conversions before changing fallback carriers, and preserve the FIFO
source and publication custody that those carriers currently provide.

#### Prepared-address integrated-product check

Three interleaved pairs compared the current ordinary release with the
retained ordinary EFA release on CPU 2. Each invocation used one perf-stat
repeat and checked both DREAM answers against pinned OTP 29.0.5:

| Workload and exact result | Total CPU median and range, baseline to candidate | Paired changes |
| --- | --- | --- |
| `ring:run(1000,750000) -> 750` | 6.178 s (6.131 to 6.250) to 6.234 s (6.234 to 6.247) | +0.91%, -0.04%, +1.68% |
| `ping_pong_bench:run(300000) -> 300000` | 33.233 s (33.078 to 33.265) to 32.828 s (32.824 to 32.896) | -1.11%, -0.77%, -1.22% |

Boot-subtracted CPU medians moved from 6.087 s to 6.143 s for ring, and from
33.142 s to 32.737 s for gen_server. Ring instructions moved from 58.590B to
58.372B while cycles moved from 30.779B to 31.095B. Gen_server instructions
moved from 257.860B to 258.058B while cycles moved from 156.820B to 155.307B.
OTP boot accounted for about 40 to 42% of ring task-clock and about 31% of
gen_server task-clock, so the total CPU row is retained alongside the
subtracted result. DREAM boot was below 1% for both workloads.

This is a small mixed integrated-product result, not a useful overall gain.
The prepared-address candidate is rejected and deleted; this comparison does not
isolate that Store change from intervening runtime changes. It also does not
establish restoration of the pre-arc ceiling or qualify the unaffected full
workload basket. The bounded attribution detour stops here.

External logs, summary and hashes are under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/prepared-address-053ebc138/paired-ring-genserver-3pairs/`.
The adjacent candidate and comparator manifests record source and binary
identities. No raw perf output is tracked in Git.

#### Graphtrace-to-tail staging screen

The direct-trace candidate removed intermediate generic term-plan staging
before the existing canonical tail writer. Its focused graph-copy and tail
laws passed. In three interleaved CPU 2 ring/gen_server pairs against the
ordinary release baseline, the median paired whole-command ring task-clock
improved by 2.69%, and median paired gen_server task-clock moved by +0.22%.
Boot-subtracted task-clock,
instructions and cycles moved by -2.72%, -2.06% and -2.78% for ring, and by
+0.22%, +0.49% and +0.51% for gen_server. Positive values denote candidate
regressions. The candidate removed staging work and was deleted only because
it missed a fixed 5% retain rule that no longer applies; re-judge it against
the current code (`docs/stewardship/performance.md`). No additional repeat or
profile of it was performed. The [complete screen record](runs/c1-c3-broader-runtime-2026-10-11.md#message-graph-copy-direct-tail-staging-screen)
records the exact source and binary identities, pair values, OTP results and
external evidence path.

The canonical current-row pin trial is also rejected and deleted. It removes
repeated current-owner directory discovery while preserving fresh locked
phase, generation, route epoch and home checks. Focused migration/close and
existing Store/send laws pass, but matched ordinary release measurements
do not provide a useful CPU gain on the same inputs above:

| Pair | Ring total CPU, parent to candidate | Gen_server total CPU, parent to candidate |
| --- | --- | --- |
| First | 6.286940 s to 6.358550 s (+1.14%) | 33.077610 s to 33.045580 s (-0.10%) |
| Second | 6.339580 s to 6.348230 s (+0.14%) | 33.038160 s to 33.896890 s (+2.60%) |

These completed runs exit successfully with pinned OTP answer checks. The
candidate is slower on ring in both pairs and on gen_server in the second, so
the screen stops early without further candidate runs or profiling. This
rejects the cut; it does not establish a precise regression estimate, qualify
the full maintained basket or restore the overall performance ceiling.

An already-running third parent run also completes with a correct answer;
it has no candidate counterpart and is excluded from paired comparisons.
Copied binaries, exact source manifests, hashes and logs remain externally
under `/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/row-pin-screen/`.
The dedicated source worktrees and build targets are removed after measurement.

Sources: [ordinary Dispatcher send](../../crates/dreamvm-interp/src/lib.rs),
[complete local transaction](../../crates/dreamvm-sched/src/process_kernel/send.rs),
[graph-copy staging](../../crates/dreamvm-term/src/execution_word/region_set/storage/direct_copy.rs),
and [stopped resident disposition](../../crates/dreamvm-sched/src/resident_store.rs).

### P3: allocation and runtime context are multipliers

Opaque allocations still capture an origin, admit it to a locked address index,
charge counters and remove it on final release. Qualified allocator-aware
buffers bypass that index while retaining the original accounting handle.
The installation's [3.71 percent matched ring task-time increase](runs/allocation-origin-cpu-2026-10-09.md#complete-canonical-fragment-payload-custody)
passes its bounded activation gate. It does not establish the tax on compiler
allocation patterns or explain the much larger old/current gap.

Current samples also include identity access, trace retirement, microstate
phase changes and BIF context destruction. Some dynamic enablement and fresh
lifecycle checks are mandatory. Their repetition and temporary allocation
volume are implementation choices. The term-feature profile raises allocator
shares despite adding no new heap authority, making producer amplification a
more useful question than another isolated index variant.

**Question:** Which substantial current compiler operations produce temporary
indexed allocations or repeatedly establish unchanged context? Attribute the
producers through the same caller capture. Separate known-origin and opaque
allocation routes; do not claim that all temporary storage uses the index.

`VmGlobalGuard` retains the System scope across scheduler turns, and the
ordinary scheduler enters one Processes scope for the full resident slot
([run loop](../../crates/dreamvm-sched/src/run_loop/mod.rs)). Atom, binary,
code and ETS producer scopes change the actual category and must restore it at
the original boundary. Do not extend a process scope across scheduler service
work or another slot. VM-origin opaque standard-library allocations can outlive
their producer scope, cross threads, and release after VM shutdown, so their
exact origin and final release remain per-allocation index work
([origin tracking](../../crates/dreamvm-alloc/src/provider.rs)). The selected
`OriginAllocator` handles already bypass that index for private buffers when
their existing owner can retain the original handle. Current allocator samples
do not identify a compiler scratch producer whose complete lifetime can move to
that route. The current counter-path capture assigns 3.95 percent of self
samples to origin admission and 3.74 percent to removal, but it is not compiler
attribution and does not identify such a producer. Preserve these boundaries
and stop context or index tuning here; there is no bounded source-backed
deletion in this slice. The broader allocation finding remains unresolved:
an owned scratch producer or a revised complete-operation interface could
reduce indexed allocation work while preserving those contracts.

**Stop condition:** preserve exact origin/final-release and dynamic tracing
semantics. Remove redundant producer work first. Stop allocator/context tuning
if its actual cost cannot materially change the row.

### P3 and later: execution publication, startup and scaling

Fused integer recursion already executes natively. It still projects canonical
X/Y/parent state into private integer scratch on resume, checks the packet and
exit, and publishes canonical state at suspension/return. Required roots and
debit/interrupt behavior are distinct from this two-representation ABI choice.
For short leaves, canonical call/frame setup also limits amortization: current
nomination follows ordinary setup, whereas the preceding leaf entry could run
before ordinary frame construction.

Use existing zero-work controls to separate startup from body/publication on
the same subject. Do not subtract the Mix harness's different-subject boot
proxy. Fused tail execution's residual is not explained by missing recursive
coverage. Conversely, integer coverage cannot establish compiler performance.

The primary recovery rows here use one scheduler. Movement or placement cannot fix
their single-scheduler CPU cost. Birth placement already spreads unbound
children across online homes; the remembered all-births-on-one-home explanation
is obsolete. The broader campaign now supplies useful fixed-work numeric
scaling, separately from its whole-command overhead. Message and
application scaling remain measured obligations. The full unchanged
binary-parser row and parts of the wider basket still need current qualification;
a deadline miss supplies no performance estimate or differing answer proof.
Online-reduction correctness is a separate acceptance prerequisite: unbound
residents must evacuate and explicitly bound residents must park correctly.
Deferring scaling measurements does not defer those ownership obligations.

## Suggested next sequence

1. Keep the rejected [ADR 0056](../decisions/0056-complete-borrowed-native-loops.md)
   implementation deleted and its performance evidence in the run record. The
   It was rejected under a since-removed 20% rule despite cutting CPU by 14.84%
   at +S1 and 23.28% at +S4, and the bounded profile did not identify usable
   callers. Re-evaluate it under `docs/stewardship/performance.md` before
   deciding whether to recreate it.
2. Evaluate the distinct bounded hypothesis in
   [ADR 0057](../decisions/0057-prepared-bif-effects-in-native-loops.md) only
   after its real invocation and retirement law proves generated activity,
   continuous Ref-root custody and exact yield/resume behavior. Its direct
   feature remains default-off, and the paired +S1 threshold is a local gate,
   not closure of the pre-arc or pinned-OTP recovery ceiling.
3. Reassess complete synchronous operations alongside compound comparison and
   message publication as active high-impact owners. The rejected engine's
   context and source-receipt self costs identify producer work to inspect,
   but do not attribute the ordinary runtime's inclusive cost or predict gains.
   Use current caller evidence to select complete boundaries and retain their
   existing correctness and ownership contracts.
4. Apply current Mix callers to material writable, file-return, import and
   semantic boundaries. Identify actual replacement and refusal choices before
   another writer change; do not use old dominance percentages.
5. Preserve the broader ETF and maintained workload qualifications. The full
   binary-parser row and parts of the wider basket still need current
   qualification; an earlier deadline miss supplies no performance estimate
   or differing-answer proof.
6. Reuse narrow behavioral and pinned-OTP evidence during implementation. Run
   affected frozen workload rows when a meaningful boundary changes. Reserve
   integrated gate/nextest and final preflight for an acceptance candidate.

This sequence needs no new benchmark framework, permanent event registry,
source-spelling guard or exhaustive packet. It focuses on CPU and complete
operation costs. Memory accounting and density remain correctness/resource
constraints; small footprint differences do not determine these priorities.

## Explanations to retire or narrow

- The native flag alone cannot recover messages or compiler operations.
  Historical message JIT-off controls and the term-feature regression show why.
- Current completed compound comparisons do not universally force another
  quantum. Map drivers also have same-loan completion paths.
- Synchronous counter settlement does not restore its RunLease on every call.
  Identity append's source retirement does restore it, within the same slot.
- ETF's reused `MapUpdate` workspace names do not imply maps. Its fixture's
  compound comparison is material; GC/replacement is not its leading cost.
- Fitting imports do not universally traverse the retained graph. Single and
  eligible multi append differ from replacement and snapshot/output paths.
- Ordinary fitting term-tail construction does not universally rebuild the
  cold-record directory. Its lightweight source differs from generic imports.
- Missing append-first code, linear resident HAMT routing and dominant tuple
  updates are not current diagnoses. Live source and prior bounded evidence
  already reject them. Float/merge corrections must be treated as completed.
- Generic helpers existed in the old JIT and exist in OTP. Their existence is
  not a cost model; region size, helper work and transition frequency are.
- Old caller percentages cannot be accumulated or applied to the current tip.
  The latest self profile also cannot identify every caller or predict gains.
- Startup and scheduler placement cannot explain the large compiler rebuild
  gap. A fresh-VM no-op still executes substantial Elixir/Mix work.
- The numeric fixed-work control does show improved execution and useful
  scaling over the predecessor. Whole-command startup and other workload
  families still miss their references.

## Evidence and replay

The subsequent frame-pointer caller recordings and broader script measurements
are documented in the [broader runtime record](runs/c1-c3-broader-runtime-2026-10-11.md).
They recover useful ordinary Rust parents while remaining diagnostic build
evidence. The original recordings below retain their original limits.

Original raw recordings remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-post-closeout-perf/`.

- `before-reference-commit.txt` binds the historical DREAM/erly sources.
- `scoped-term-wrap-source.txt` binds the frozen same-source releases and their
  executable SHA-256 digests. Current research has no intervening source,
  harness, fixture or lock changes relative to that benchmark boundary.
- `scoped-term-wrap-*` and the command-prefixed logs preserve the qualified
  repeated timings and correctness boundaries.
- `structural-research-{default,term}-profile-macro.log` contains the complete
  diagnostic harness outcome. The matching `*.command` files distinguish
  rebuild, no-op and boot recordings.
- `structural-research-{default,term}-{rebuild,noop}-self.txt` retains the leaf
  reports. Default recordings contain approximately 4,000 rebuild samples and
  469 no-op samples; term recordings approximately 11,000 and 741.
- `structural-research-term-{observe,ready}-annotate.txt` retains the annotated
  admission functions. These are local event-period percentages.

The external diagnostic wrapper forwards the existing harness arguments to
the exact frozen executable with:

```console
perf record -F 99 -e cycles:u --call-graph dwarf,8192 \
  -o RECORD.data -- FROZEN_DREAM_EXECUTABLE HARNESS_ARGUMENTS
```

It is supplied as `DREAM_CLI_BIN` to `scripts/perf-macro.sh` with `ROUNDS=1`,
`SCHEDULERS=1`, CPU-2 affinity and the existing on-disk target/scratch paths.
The products run serially. Reports use `perf report --stdio --no-children`;
annotation uses the exact recorded executable and function. No Rust rebuild,
runtime instrumentation, benchmark-input change or full test sweep occurs.
DWARF does not recover useful inclusive parents from these releases. The
recordings are accepted only as leaf and instruction-block diagnostics, with
no new qualified wall-time claim. Follow-on decisions must retain these limits.
