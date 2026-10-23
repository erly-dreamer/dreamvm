# Performance recovery

Status: paused. This plan tracks unfinished implementation and acceptance.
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

The [October 22 comparison](../perf/runs/runtime-basket-refresh-2026-10-22.md)
is frozen before later local changes and does not establish original-basket
recovery. Use current attribution on the retained workloads to choose the next
boundary. Earlier instruction projections are design hypotheses, not current
costs or completion estimates.

## Remaining effects and custody work

The [S1 custody design](../design/s1-run-lease-custody-proof.md) and
[ADR 0059](../decisions/0059-run-lease-custody-proof.md) describe the integrated
claim cut. The ADR remains proposed; reconcile its full acceptance requirements
with the existing lifecycle, movement and counter-law evidence before changing
its status. [S2](../design/s2-slot-scoped-storage-access.md) is accepted under
[ADR 0060](../decisions/0060-slot-scoped-storage-access.md), not a new
implementation stage.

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
  stocks, then preserve old storage through Minor without visiting old object
  words or cold children. The safe physical owner is integrated; its current
  replacement collector is not preserving Minor.

The detailed S5 series requires the complete literal and semantic-stock cuts
before preserving Minor. Reuse the current safe initialized buffers and typed
cold records. Retired raw kernels and historical ADR exceptions grant no
permission for new unsafe code.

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
