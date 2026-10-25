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

The [October 24 refresh](../perf/runs/runtime-cost-refresh-2026-10-24.md)
remains the latest complete seventeen-command CPU basket. Every row in that
frozen product remained above the historical reference, from mutual recursion
at 1.09x to long append at 13.13x. A later focused comparison measured the
published reader-bound forwarding cut on the original 5M and 200M append
inputs: CPU is 61.6% and 88.2% lower than its published parent, but remains
3.14x and 1.55x the pre-C1/C3 reconstruction. The focused run does not refresh
the full basket. See the
[dated forwarding comparison](../perf/runs/reader-bound-forwarding-2026-10-24.md)
for identities, ranges and limits. This recurrent host-return cut is already
integrated; do not reimplement it. Continue against the remaining recurring
costs, and do not claim full recovery without a matched original basket.
Repeated gen_server, short-append and ETF CPU increases in the full refresh
still need attribution. Lower instruction counts do not establish lower CPU
cost. Earlier instruction projections remain design hypotheses, not current
costs or completion estimates.

The selected [private native-child body](../perf/runs/native-child-body-2026-10-25.md)
removes repeated public-entry setup through the existing binding and reader
loan. The original external-call workload uses 24.3% less CPU and 31.0% fewer
instructions than its parent, but remains 2.42x historical CPU. Append and ring
controls are near flat; gen_server repeats a 1.4% to 1.7% CPU increase with
unchanged instructions. Keep that attribution open and do not claim a general
native or message-loop recovery.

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
7. Select map/literal ownership on complete update, collection and transfer
   consumers. Compare the map directions early alongside general collection
   work, before adding representation-specific age/custody machinery.

Correctness work begins at the affected boundaries: local MONITOR publication
and logical schedule-out, compiler completion, Fiber self-call/late replies,
and narrow trace/alias regressions. A fetch change cannot expose a MONITOR not
yet published. Native monitor acknowledgement has its own contract. Preserve
both rather than applying one timing rule to every home.

The retained CPU refresh is complete. Select the next implementation boundary
from those measurements and current source. Focused accounting,
monitor-publication, native handoff and reduction checks pass; final release
checks in both repositories remain open. The current-owner allocation cache,
retained logical allowance and pressure-replay contracts live in their owning
crate scopes and reduction design.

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

The active map/literal cut is not yet an integrated candidate. Canonical
Fragment transport and direct/literal-area readers pass nested-map, private
node and multi-root area-import controls. Remaining detach and binary-owner
consumers, map/cold accounting and legacy producer deletion still need
completion. Flat merge must retain the original right head for a left-key
subset and co-age an equal-key literal keys tuple with an Old target.
Queue conversion's complete-root growth and exact shared signal-cost
settlement are implemented. The real Fiber apply and direct-kill controls
pass; complete joined runtime qualification remains required. A settled
Fiber retains its original BEAM task until conversion finishes.
Permanent copy refusal must select the
existing process terminal after lease restoration; allocation refusal remains
retryable. Live successor accounting must retain original signal order
without rescanning accepted lane prefixes on every adjustment slice.
Retained message-fragment custody
passes focused GC collection and observation controls, including unreachable
attached direct and cold allocations. These checks do not establish
young-only traversal or qualify the complete runtime cut.

[S5](../design/s5-bounded-data-operations.md) and proposed
[ADR 0063](../decisions/0063-bounded-data-operations.md) retain these outcomes:

- Complete remaining map/list semantic consumers, decode claim/fill/publish,
  binary part construction and inline short scans at the actual remaining
  reduction budget. Equality and order BIFs are already synchronous; ETF
  encoding already uses the selected movement fence and accounting owner.
- Replace copied module and persistent-value literals with complete literal
  areas, carrier mappings, accounting exclusion and purge/release consumers.
  Existing literal-origin optimizations do not establish that cutover.
- Complete OTP heap geometry with accurate shared-map and persistent-value
  stocks, then remove Old traversal from the physical Old-preserving Minor
  path. That path now retains the source Old buffer, stable cold slots and all
  Old strong owners while conservatively tracing Old objects and children.
  True young-only traversal still depends on closing its Old-to-Young writers,
  literal-release edges and binary-vheap escalation rules.

Committed ordinary occupancy now serves reporting and policy through the
existing selected-family census. Native-record admission charges retain their
broader marked projection without leaking into ordinary stocks. Physical
Old-buffer preservation can proceed before the complete map/literal redesign; retaining conservative Old traversal is an
explicit intermediate boundary. Young-only Minor still needs complete strong
Old retention, legal placement and mutation, literal release and binary-vheap
escalation. Exclusive-unread accounting depends on shared-graph reachability
and cannot be replaced by message receipts. Do not call a relocating literal
exception preserving Minor. Reuse safe initialized buffers and typed cold
records. Retired raw kernels and historical ADR exceptions grant no
permission for new unsafe code.

The active ownership cut uses safe heap-owned Flat/HAMT nodes, actual Flat
keys tuples, typed private map links and canonical node-format Fragment
transport. Qualified immutable literals share one published area; ordinary
transport copies reachable allocations with one cohort-wide allocation memo.
Complete projection, hashing, point updates, collection, detach/import and
release consumers before removing the legacy resident map paths or ordinary
Minor's conservative Old traversal. This implementation is not yet qualified.

Module literal preparation emits the selected node format, with shared map-key
and Flat/HAMT threshold qualification. Complete actual runtime qualification
before treating the producer boundary as closed. Unread literal release scans whole attached
allocations, including unreachable fields and typed area/private-map links;
combined behavior and refusal qualification remain required. New copy fragments
must stay with their original message through precommit capacity admission.
The lower collector retains and remaps whole selected off-heap and signal-held
cohorts, including unreachable allocations. Focused collection and retired-area
copy tests qualify its receipt transaction; complete the joined runtime
consumer before accepting it. Actual on-heap or matched-fragment incorporation
clears their receipts. Coordinate-preserving growth keeps its layout generation;
relocating collection advances it and publishes refreshed receipts in the same
commit. The GC-need
scan's process fragments and the collector's retained queued fragments have
different source contracts. Ordered queue-mode conversion remains unfinished.

The dictionary resource cut now uses one move-only bucket-root owner for
native and interpreted processes. `put/2` builds heap-owned key/value tuples
and collision conses, and the real bucket vector length supplies the scan
extent retained after `erase/1`. The BIF result and changed heads share one
fallible build cohort; native and BEAM custody move the same owner. Qualify
the complete producer and consumer boundary with pinned-OTP BIF behavior,
moving GC, binary/resource retention, native handoff and release accounting
before treating this cut as complete.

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
