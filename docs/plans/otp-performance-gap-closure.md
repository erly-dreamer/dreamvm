# Performance recovery

Status: active. This plan tracks unfinished implementation and acceptance.
The [runtime delivery plan](runtime-architecture-ceiling-removal.md) owns the
shared Rust interop consumer; [performance status](../perf/status.md) owns
qualified numerical claims and [dated runs](../perf/runs/) retain provenance.
Rust interop and performance are equal shipping requirements under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md).

## Outcome and current boundary

Recover every row of the coherent pre-C1/C3
[historical default](../perf/runs/v0.8-full-baseline-2026-08-02.md) on its
retained workload, input, features and recorded metric. Pinned OTP remains the
behavior oracle, including reductions and yields; historical reduction errors
are not compatibility authority. Preserve the supported Rust process homes,
same-pid apply, typed services, embedding, Rustler profile and distribution.

Claim-backed custody, slot-scoped storage and dispatch gates are integrated.
The selected runtime also has eligible in-dispatcher effects, synchronous
relations, fenced ETF encoding, safe RegionSet storage, bounded integer native
calls, and the measured iterator and preparation improvements. Their current
contracts live in the owning scopes and decisions. Do not reimplement them
from the historical starting points in the S1 to S5 designs.

The latest complete basket and focused comparisons are recorded in
[performance status](../perf/status.md) and their dated runs. They qualify
only their frozen sources. The current map/literal integration candidate
still needs the matched original basket; focused improvements do not
establish complete recovery. Repeated gen_server and ETF CPU regressions
need attribution even where instructions decrease.

The borrowed runtime identity-owner optimization was evaluated and removed.
Its message-loop instruction savings came with a reproducible external-call
CPU regression. Current-slot and selected-send consumers retain their original
lifecycle-qualified projections.

## Implementation priorities

Use current source and matched measurements to choose the highest-value
remaining boundary. Large work is not a reason to substitute an easier task.

1. Attribute and remove remaining recurring slot/call work on the retained
   workloads. Immutable BIF row facts, current-process target selection and
   scoped tuple coordinate reuse are integrated. Preserve dynamic costs, panic
   containment, reductions and trace boundaries while finishing real consumers.
2. Complete young-data collection on the existing physical Old-preserving
   collector through actual roots, literal, binary and cold-owner consumers.
   Extend ordinary stock coverage only with its matching semantic census and
   real consumers.
3. Reduce inactive resident storage and large by-value transfers. Price active
   allocation, cancellation and retained peak as well as idle type size.
4. Finish local message and request transactions through existing S3 effects,
   receiver alias folding, ordered publication and real native wake paths.
5. Extend useful native coverage where profiles show host projection, including
   binary matching and collecting helpers before general term-bearing calls.
   Measure same-module lease traffic across schedulers.
6. Remove attributed startup preparation and construction through current
   loader and persistent-value owners.
7. Finish the selected map/literal ownership boundary through remaining
   semantic consumers, exact accounting and the real young-data collector.
   Do not add representation-specific age/custody machinery ahead of those
   consumers.

Correctness work begins at the affected boundaries: local MONITOR publication
and logical schedule-out, compiler completion, Fiber self-call/late replies,
and narrow trace/alias regressions. A fetch change cannot expose a MONITOR not
yet published. Native monitor acknowledgement has its own contract. Preserve
both rather than applying one timing rule to every home.

Select remaining work from current source and matched measurements. Integrated
correctness and release qualification remain open; existing accounting,
monitor-publication and handoff controls qualify only their affected paths.
The current-owner allocation cache, retained logical allowance and
pressure-replay contracts live in their crate scopes and reduction design.

The [interop plan](first-class-rust-beam-interop.md) owns retained-source typed
decode and monitored native requests in parallel. SDK decoding does not own the
ETF BIF benchmark. Preliminary profiles nominate work; they do not establish
exact gains, release density or new numerical standing.

## Resident footprint

Move large infrequent detach/map/operation holders out of every idle process
at existing fallible admissions. Retain exact roots, cleanup and source on
refusal. Transfer and restoration keep preadmitted typed storage; boxes of
different custody types are not interchangeable merely because sizes match.
Do not collapse holders into one enum without establishing legal overlap.

Use the existing same-child release density harness for idle, active and
post-peak populations, alongside allocations and cycles per operation. Peak
RSS of a short ring command is not parked-process PSS. Choose justified size
bounds from the implemented composition rather than turning estimates into
architecture laws. Reuse bounded scratch only where actual consumers benefit.

## Remaining effects and custody work

The [S1 custody design](../design/s1-run-lease-custody-proof.md) and
[ADR 0059](../decisions/0059-run-lease-custody-proof.md) describe the integrated
claim cut. The ADR remains proposed; reconcile its full acceptance requirements
with the existing lifecycle, movement and counter-law evidence before changing
its status. [S2](../design/s2-slot-scoped-storage-access.md) is accepted under
[ADR 0060](../decisions/0060-slot-scoped-storage-access.md), not a new
implementation stage. The resident slot-request cell and typed heap lender
serve interpreter, native and fitting-effect consumers; the old per-instruction
callback and erased lender are deleted. Selected BIF rows retain their
resolved cost/provider identity and immutable classification. Current-process
queries avoid owned target reconstruction, and multi-field BIF/interpreter
tuple reads reuse their checked coordinate. Remaining operation costs belong
to their actual consumers and measured execution boundaries; these cuts do not
establish numerical recovery.

Finish the remaining [S3 effect boundaries](../design/s3-effects-commit-in-place.md):

- Remove avoidable settlement across the complete gen_server transaction.
  Eligible peer and self sends, alias replies and local monitor/demonitor
  paths already have dispatcher consumers; wider payloads and refused paths
  retain their existing owners.
- Complete single-copy same-owner delivery for the required payload families
  and reuse effect scratch where the complete transaction justifies it.
- Qualify slots, settlements, context switches, allocations and origin work on
  the real retained workloads. Existing law tests still permit costs above
  the full S3 targets; a faster eligible subcase does not close those laws.

[ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md) remains accepted
in part. Preserve receiver-side alias decisions, prior-signal ordering,
fenced heaps, trace effects, refusal and once-only terminal retirement.

## Remaining native execution work

[S4](../design/s4-native-frames-and-links.md) separates the bounded ABI 2.1
production capability from the broader proposed
[ADR 0062](../decisions/0062-native-stack-links-and-helpers.md).

- Keep useful term-bearing work native through general linked calls and
  helpers, including callers outside the admitted closed-integer child case.
- Supply walkable native frames, exact roots and generation leases through
  collecting, observing, suspending and mixed Rust/BEAM boundaries.
- Complete link cells and the per-VM helper table through actual call, BIF,
  binary-match, allocation and relation consumers.
- Remove remaining host-loop exits, repeated parent verification and repeated
  warm call work where the owning laws require it.

Quiet in-slot budget continuation, retained banks and warmed site facts are
already implemented. Their local evidence does not qualify the remaining
linked-call product or historical recovery. The interpreter remains an
independent execution tier and oracle.

## Remaining data-operation work

The joined candidate uses safe heap-owned Flat/HAMT nodes, canonical
node-format Fragment transport and shared immutable literal Areas. Direct,
Area and Store/Hybrid source roles use the rooted per-role schedule for bounded
semantic map operations. Direct and Area ETF traversal binds cursors to public
roots and publication receipts. A cold Store descriptor accepted by detach
discovery still plans an opaque Store manifest that the selected node writer
cannot publish. Ordinary alias-preserving Fragment import captures joined
Stores into Direct graphs; its fast path rejects cold descriptors, and the
message fallback materializes them. Point updates and relocation retain paths
for existing cold descriptors. Complete the birth and consumer reachability
audit before deleting those paths or treating the constructed-source failure as
unreachable. Preserve immutable legacy Fragment map projections, original
source identity, aliases and bounded work. Integrated workspace nextest and
release qualification remain open.

Direct detach uses one budgeted session through discovery, copying, validation
and publication preparation. Native consumers retain its physical work receipt;
synchronous drains preserve cancellation custody until source and resident
loans end. The [GC scope](../crates/dreamvm-gc.md) owns that contract. Physical
detach work does not supply selected send's separate OTP copy debit.

The final writable-carrier pin remains one indivisible publication tail after
bounded preparation. Qualify its fairness and resource cost on large cohorts,
preserving all-or-nothing source pins and exact refusal. Its actual work may
exceed the remaining turn allowance; current list recovery does not close this
writable-carrier obligation.

Native metadata admission still gathers the complete process dictionary before
starting cohort preparation. Replace that source scan with bounded rooted
admission through the existing receiver before claiming metadata fairness.

[S5](../design/s5-bounded-data-operations.md) and proposed
[ADR 0063](../decisions/0063-bounded-data-operations.md) retain these outcomes:

- Finish the remaining map/list semantic consumers and decode claim/fill/publish,
  binary part construction and inline short scans at the actual remaining
  reduction budget. Equality and order BIFs use synchronous paths; ETF uses its
  selected movement fence and accounting owner.
- Complete S5c lifecycle and removal of the remaining weak `literal_origins`
  authority across immutable producers, carriers and release. Eligible
  persistent bindings already copy inherited literals once into a binding-owned
  Area and preserve that source on lookup. Supported maps participate; a Fun
  or NativeRecord makes the binding copy-only. Module-literal Areas are a
  separate producer and do not close this binding-specific acceptance.
- Complete selected send's semantic copy debit through its original
  sender/receiver transaction.
- Complete the cold process HAMT and MapOrigin birth audit across ordinary and
  message imports, point updates and relocation. Close the dangling detach
  plan and writer boundary for any admitted source, then delete unreachable
  cold producer and manifest paths. Keep the detached/table
  `PersistentMapStore`, immutable literal Areas, and original Fragment locus
  and binding semantics.
- Complete exact map/cold occupancy, shared-root debit and OTP heap geometry,
  including shared-map and persistent-value stocks.
- Preserve Flat merge identity for a left-key subset and co-age equal-key
  literal key tuples with Old targets.
- Complete young-only Minor by auditing real Old-to-Young writers, literal
  release edges and binary-vheap escalation. Minor currently preserves the
  original Old buffer and owners but conservatively traverses Old.

Ordinary occupancy already uses the selected-family census, but shared-map and
cold-family accounting remains incomplete. Exclusive-unread accounting still
depends on graph reachability and cannot be replaced by message receipts. Do
not remove conservative Old traversal until strong Old retention, legal
mutation, literal release and binary-vheap escalation are covered by the real
consumers. Continue using safe initialized buffers and typed cold records.

## Startup and local costs

The measured Stored archive remains selected. Embedded archive digests are
already generated at build time and supplied to runtime archives. Remaining
startup work includes raw-module and BIF-fingerprint preparation, bounded
persistent-term detachment and literal activation, where current attribution
shows those costs. Keep observable kernel I/O processes and make their normal
execution cheaper. Do not reopen the rejected boot-image path without new
workload evidence; dormant-carriage cleanup has its own backlog entry.

[Term preparation follow-ups](term-preparation-and-ownership.md) retain leaf
optimizations. Additional accounting, reduction and dispatch changes must be
chosen from their current consumers rather than the old tunables list.
Measure full application/compiler, socket, compression, timer and distribution
work where the original attribution did not cover it.

## Acceptance and measurement

For each changed boundary:

- Meet its exact mechanism laws on real committed BEAM fixtures and delete the
  superseded production path.
- Preserve pinned-OTP output, errors, order, reductions, yields, code lifetime
  and the [interop obligations](../design/structural-change-interop-compatibility.md).
- Freeze source, executable, features and input identity. Measure the retained
  affected workload and shared-boundary controls with existing rigs.
- Use serialized, pinned, interleaved runs. Instructions establish executed
  work; CPU, cycles, contention and memory answer their respective questions.
  Keep diagnostic builds separate from ordinary release timing.
- Revisit attribution when a mechanism law holds but the row does not improve.
  Follow the working loop for focused checks and integrated validation.

At one integrated release candidate, recover every original row's recorded
metric without averaging away a miss, changing inputs or subtracting boot
across commands. Report whole-command and work-only costs separately. Qualify
first/warm same-pid calls, conversion, queued receive, cancellation, idle wake,
nested calls and mixed-load latency. Establish scaling, online-scheduler
semantics, fairness, density, peak/backlog space, shrink and final-owner
reclamation. Required integrated correctness, safety and release checks must
pass. An unmeasured row remains open.
