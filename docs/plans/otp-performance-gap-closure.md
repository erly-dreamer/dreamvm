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

The latest complete quiet-host matrix is recorded in the
[integrated structural recovery qualification](../perf/runs/structural-recovery-qualification-2026-11-18.md)
and summarized in [performance status](../perf/status.md). Inline `BigInt`
storage in `RegionSet` (retiring `ColdRecord::BigInt`), direct limb arithmetic,
zero-intern `AtomIndex` hashing and resident HAMT equality, per-module
`ModuleEpoch` native invalidation, lock-free per-function cold JIT observation,
single-lease scheduler signal/service/alias settlement, `PortableSmallMessage`
transport, `DirectGraphAppend` leased-binary tails, `dreamvm-fiber` in-slot
desire batching, `YoungCursor` `gen_tcp:recv`, bounded synchronous `jiffy`,
`maps`, `lists:reverse/2`, `phash2`, `zstd`, and `crypto` fast paths, and
cold-boxed custody/terminal holders (`5.207 KiB/proc` at `10K` and `4.331
KiB/proc` at `100K` idle workers) are all integrated.

Recursion, tail-call, socket binary/list receive, `binary_parse`,
`counters:add` (`+S1`/`+S4`), `jiffy` encode/decode, `zstd`, idle process
density, Rust `send_owned`, small-message distribution, and positive `+S1 ->
+S4` Phoenix scaling now meet or surpass pre-C1/C3 standing. Full-basket
recovery remains open on `ring`, `gen_server`, `etf_roundtrip`, `sieve`,
`50,000!` `factorial`, `tls_record`, `zlib_codec`, `timer_churn`,
`crypto_aead`, `256 KiB` fragmented distribution, fresh-VM Mix compilation, and
full-stack Phoenix channel latency.

The borrowed runtime identity-owner optimization was evaluated and removed.
Its message-loop instruction savings came with a reproducible external-call
CPU regression. Current-slot and selected-send consumers retain their original
lifecycle-qualified projections.

The canonical-state native experiment is rejected and removed after both
original request and ring regress against ordinary default. Its focused
semantic controls pass, but it fails the explicit performance fence. See the
[comparison](../perf/runs/scoped-transaction-2026-10-28.md#canonical-state-run-rejection-2026-10-29).
Resume attribution of shared ordinary transaction costs before another native
helper protocol. Verify candidates against current consumers: the compact
construction and scalar tuple-copy cuts already meet the allocation ceiling.

The [seated fitting-send loan](../perf/rejected/dreamvm-sched.md#seated-fitting-send-peer-loan)
is rejected after repeated ring CPU loss despite fewer instructions. Its
prepared-address and in-place borrow remove real work, but do not establish a
useful implementation. Keep the selected withdrawal path and retained failure
controls; resume attribution of a larger shared execution boundary rather than
tuning this shape's inline or layout policy.

The [streaming ETF encoder](../perf/runs/streaming-lists-2026-10-29.md)
removes redundant non-string list prescans through its actual producer and
output stream. It is an intermediate trade: original ETF CPU improves while
an independent ring repeat costs more CPU. Keep its pre-encoder parent as a
control for the shared current-resident custody cut; a gain over this
intermediate regression alone is not historical recovery.

The [direct current-process owner](../perf/runs/direct-current-ownership-2026-10-29.md)
removes repeated current access machinery through actual scheduler, interpreter
and Process consumers. Source review, affected strict lint, focused lease laws
and native-only compositions pass. The integrated gate passes; the workspace
sweep finds only an expected callback-diagnostic mismatch, whose reviewed
snapshot correction passes the focused UI suite. Its ring gain against the encoder parent and small repeated ETF cost
are local trades, not original recovery. Next shared-execution work must target
a substantial attributed boundary rather than another field or inline change.

The [canonical instruction results](../perf/runs/canonical-results-2026-10-29.md)
uses the existing canonical outcome
through ordinary and native producers and settlement, removing duplicate stop
translation. Completed stateless requests carry their existing published phase
through custody to the scheduler installer. The original invocation, retry and
retirement owners remain. Affected strict lint, independent reviews, focused
native controls and the default interpreter/scheduler library suite pass.
Matched assembly shows narrower transport with mixed caller/callee changes;
original-workload comparisons support modest local gains. The integrated gate
passes. Historical recovery and wider resource qualification
remain open; this introduces no new runtime authority.

## Implementation priorities

Use current source and matched measurements to choose the highest-value
remaining boundary. Large work is not a reason to substitute an easier task.

1. Attribute and remove remaining recurring slot/call work on the retained
   workloads. Immutable BIF row facts, current-process target selection and
   scoped tuple coordinate reuse are integrated. Preserve dynamic costs, panic
   containment, reductions and trace boundaries while finishing real consumers.
   Live pending-work enforcement now uses the existing scheduler defaults cache
   through its actual homes; the [comparison](../perf/runs/live-pending-policy-2026-10-30.md)
   qualifies local gains. Same-frame settlement is rejected and removed; the
   canonical result copy still needs a justified complete consumer cut.
   The [extended Process BIF read loan](../perf/runs/process-bif-loan-2026-10-28.md)
   is rejected after mixed workload results and an adverse ETF comparison.
2. Complete young-data collection on the existing physical Old-preserving
   collector through actual roots, literal, binary and cold-owner consumers.
   Extend ordinary stock coverage only with its matching semantic census and
   real consumers.
3. Reduce inactive resident storage and large by-value transfers. Price active
   allocation, cancellation and retained peak as well as idle type size.
4. Finish local message and request transactions through existing S3 effects,
   receiver alias folding, ordered publication and real native wake paths.
5. Extend useful native coverage where current profiles show remaining host
   projection or collecting work before general term-bearing calls. The bounded
   scalar start/match consumer is selected under ADR 0065; profile that ordinary
   product before choosing another helper family. Separate binary matches/split
   scans are actual work, not removable match setup. Measure same-module lease
   traffic across schedulers.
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

The retained-Young collector stages live data and retains its buffer
when capacity is unchanged and the final extent leaves space. Full extent and
growth use replacement. Private geometry controls and a focused runtime
comparison and original-workload measurements are complete. The integrated
gate and workspace nextest pass; broader qualification remains pending. The
[dated report](../perf/runs/young-only-collection-2026-10-27.md#retained-young-backing)
keeps their distinct build classes and limits.

The [collector workspace comparison](../perf/runs/gc-workspace-comparison-2026-11-14.md)
qualifies bounded worker reuse and zero requests in warmed fitting collection.
Its real Minor controls improve while ring CPU rises 2.4% against the frozen
predecessor. Reassess that cost when changing slot, transfer or code layout;
the existing census does not attribute it to extra root-admission frequency.
Preserve exact arbitrary Old exclusion attribution and original semantic sizing
when reducing remaining collection work.

## Resident footprint

The selected cold map storage admits complete query and update holders
at their existing fallible boundaries, retaining exact roots and typed transfer
storage. Its [density and active-operation comparison](../perf/runs/cold-map-holders-2026-10-29.md)
shows lower parked BEAM PSS and a repeated small wide-query CPU cost. The trade
is accepted; the integrated gate and workspace tests pass. Native and
Fiber density and wider lifecycle qualification remain open.

Continue moving other large infrequent holders out of idle processes at their
actual admission boundaries. Retain exact roots, cleanup and source on refusal.
Transfer and restoration keep preadmitted typed storage; boxes of different
custody types are not interchangeable merely because sizes match. Do not
collapse holders into one enum without establishing legal overlap.

Cold classic ACCEPT preparation now uses fallibly admitted storage at its
existing ownership boundary. Test-composition Task and cleanup layouts shrink.
The combined product also reduces parked BEAM population PSS against its
parent; type size alone does not attribute that result to the ACCEPT cut.

Use the existing same-child release density harness for idle, active and
post-peak populations, alongside allocations and cycles per operation. Peak
RSS of a short ring command is not parked-process PSS. Choose justified size
bounds from the implemented composition rather than turning estimates into
architecture laws. Reuse bounded scratch only where actual consumers benefit.

The retained-list 10K probe in the collector comparison reaches 16.33 KB per
worker. Its idle workers do not perform Minor collection, so the smaller first
Old reservation cannot supply the forecasted density gain. Live counts return
after two spawn/retire cycles while requested bytes plateau above boot.
Nonempty Full backing, reusable directory capacity and allocator residency need
separate treatment; hibernation releases only part of that retained allocation.
Use this measured population and the original density controls when selecting
further holder or sizing changes. Preserve stable slot generations while
considering directory compaction; do not infer a live-body leak from PSS alone.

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
tuple reads reuse their checked coordinate. The materialization seat checks
for an empty admitted value before moving its large payload. Its existing
nonempty settlement and retirement ownership remain unchanged. Remaining
operation costs belong to their actual consumers and measured execution
boundaries. Completed scheduler results carry only their actual completed
operation failures; the entry boundary preserves conversion to the interpreter
error. The direct historical ring, gen_server and ETF
whole-child controls remain above the reconstruction. These cuts do not
establish numerical recovery.

Finish the remaining [S3 effect boundaries](../design/s3-effects-commit-in-place.md):

- Remove avoidable settlement across the complete gen_server transaction.
  Eligible peer and self sends, alias replies and local monitor/demonitor
  paths already have dispatcher consumers; wider payloads and refused paths
  retain their existing owners.
- Complete single-copy same-owner delivery for the required payload families
  and reuse effect scratch where the complete transaction justifies it.
- Qualify slots, settlements, context switches, allocations and origin work on
  the real retained workloads. The original ring, self-send and gen-call
  allocation ceilings now pass and are enforced; remaining slot, context,
  settlement, payload and resource qualification stays open.

[ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md) remains accepted
in part. Preserve receiver-side alias decisions, prior-signal ordering,
fenced heaps, trace effects, refusal and once-only terminal retirement.

Published selected-send copy accounting joins bounded resident and immutable preparation, actual owning
replacement, live-owner lookup before sequential effects, captured token roots,
reset handling and accepted-then-closed copy billing for BEAM and RustHost
senders. Focused controls cover the 63/64/65-word boundary, shared and literal
payloads, aliases, tokens, traced on-heap self identity and zero-stock external
fun forwarding. Ordinary PID/name sends retain admission mode while allowing
heap fit; fenced deferred imports preserve the selected cohort shape
independently of forced Fragment placement. These checks do not establish an
accepted S3 result or a performance gain.

The taskful Fiber, NativeRequest and MailboxAwait consumers now join that
Process-owned bounded preparation in the selected runtime. Their original Task
completions, publication fences, captured labels, once-only copy debit and
postlease retirement remain authoritative. Focused reset, refusal, request
cancellation, mailbox and Fiber controls and independent source reviews pass.

Internal same-slot continuations retain ordinary signals for actual receiver
fold, preserving alias liveness and receive order. Fitting self-alias delivery
uses the bounded canonical writer; oversized or unsupported shapes retain the
existing detach path. Focused controls retain the original allocation law,
copy-fee oracle and receiver-observed object identity. Accepted RustHost sends
settle their receipt before yielding through the original terminal authority.
Measured Process stock and captured-token root assertions match their owning
tests and inventory. Bounded native map controls retain their original per-case
deadlines under the existing isolated test policy.

The workspace corrections are joined and independently reviewed. The combined
source passes workspace nextest. The integration gate passed all stages except
its generated-lock check; actual release assemblies refreshed the stale locks
and the focused check passes. Resource-retirement and storage-opening controls
retain their original assertions. The earlier [ordinary-release comparison](../perf/runs/selected-send-copy-2026-10-28.md)
finds higher CPU for original ring and gen_server and slower raw and typed
native service rows and Fiber control. Other native ranges overlap. Most added
startup RSS is file-backed executable residency; no per-process heap-growth cause is
established. Later process-BIF and compact-construction comparisons qualify
their own frozen sources. Attribute the remaining native ingress/channel-alias
path through a bounded representative workload.
Local paid-copy requests, the broader S3 allocation and settlement targets,
and original recovery remain separate acceptance.

Synchronous rootless process-BIF returns now use the existing current-owner
result installer. An empty current Action retires only through its guarded
arrival-front claim, and a new local monitor can admit its caller-side origin
without probing the target heap. The later message still publishes the target
half in order. Original prepared results survive a fitting miss, bounded cons
keeps its growth path, and successful builds refresh current Young occupancy.
Affected tests, strict lint and independent reviews pass. The complete-call
control has removed its recurring process-BIF and selected-send settlements.
Source-free scalar and cold-leaf construction now carries its compact value
through preparation, transfer, fitting and complete-root growth, using the
existing canonical writer. Structural and rooted builds retain their graph
path. Original guarded payloads remain owned through fallible preparation and
transfer, then move into the candidate at final publication. The gen-call
allocation law enforces the full target of 52 and passes. Its ordinary-release
comparison confirms lower gen_server instruction work; CPU medians are lower
with overlapping ranges. Scalar tuple copies retain the exact lexical source
until the canonical writer commits. Single-root publication retains its actual
Fragment and literal admission custody through all Inbox consumers. The ring
allocation law enforces 2.5 and the self-send law enforces 5. The combined
source passes workspace nextest. Ordinary-release transaction and remaining
S3 qualification stay open.

Combined validation must cover occurrence-expanded OTP sizing, literal
exclusion, alternate alias and priority envelopes, tokenless self sharing and
once-only settlement before virtual SEND. Bounded preparation retains no
literal claims across yields: changed eligibility needs actual replacement and
repricing. A failed live lookup must not advance the token; an accepted copy
keeps its obligation after receiver close. Include mailbox mode reversal,
lazy ingress, earlier controls, suspended and native service, routed and alias
imports, fenced heaps and the original retry source. Ordinary-release comparison
and final integrated acceptance remain required. Owning process, GC,
interpreter and reduction references describe the delivered behavior.

## Remaining native execution work

[S4](../design/s4-native-frames-and-links.md) separates the bounded ABI 2.2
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
node-format Fragment transport and shared immutable literal Areas. Direct and
Area source roles use the rooted per-role schedule for bounded semantic map
operations. Direct and Area ETF traversal binds cursors to public roots and
publication receipts. Ordinary alias-preserving Fragment import materializes
maps into Direct graphs; immutable legacy Fragment projections retain their
original source identity, aliases and bounded work. The unreachable cold
process HAMT descriptor and its resident origin authority are removed.
The combined source passes workspace nextest; broader release qualification
remains open.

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
- Complete S5c lifecycle qualification across immutable producers, carriers
  and release. Resident weak origin rows have no admitted producer and are
  removed; checked Areas and detached source provenance remain. Eligible
  persistent bindings copy inherited literals once into a binding-owned Area
  and preserve that source on lookup. Supported maps participate; a Fun or
  NativeRecord makes the binding copy-only. Module-literal Areas are a separate
  producer and do not close this binding-specific acceptance.
- Qualify data-copy preparation through the selected-send transaction described
  above; physical detach work and portable OTP copy charges remain distinct.
- Complete remaining persistent-value occupancy and portable map geometry
  qualification. Retained Flat/HAMT sibling controls exercise the existing
  allocation-owned stock through collection, literal release and unread
  placement; they do not prove every map topology.
- Qualify remaining unpriced magic producers through their actual allocation
  and recovery contracts. The owning BIF, ETS and resource scopes identify
  these gaps. Atomics, both counters backends and typed Rustler-compatible
  native resources carry immutable producer cost through birth, recovery,
  semantic copies and collection. Native resource selectors share allocation
  size for semantic policy while physical storage reporting stays separate.
  Their existing stock-BEAM oracle covers windows, recovery, monitoring and
  shared-backing heap limits; broader target qualification remains open. Retained unread Fragments preserve their prior credit until
  collecting movement. Shell words and physical backing remain separate.
- Qualify the selected Young-only Minor across real Old-to-Young writers,
  literal release, binary-vheap escalation and runtime consumer boundaries.
  Preserve the exact generic attribution fallback for arbitrary roots.

Ordinary occupancy includes the admitted direct and cold shell families.
Sharing-aware map stock and its retained-sibling consumers use the existing
allocation authority. Remaining magic/resource producer pricing and broader
geometry qualification stay explicit.
Exclusive-unread accounting still depends on graph reachability and cannot be
replaced by message receipts. The ordinary Minor stops at qualified Old coordinates; arbitrary exact attribution
can still trace Old graphs. Continue qualifying strong Old retention, legal
mutation, literal release and binary-vheap escalation through real consumers,
using safe initialized buffers and typed cold records.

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
