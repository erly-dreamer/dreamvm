# Application-impact execution order

The frozen input snapshot contains 506 unresolved findings across
26 reports: 274 scheduler findings through F0313 (F0312 absent), 83 interpreter findings
through F0085, eighteen xtask findings through F0018, and six new Rustler
shim findings through F0006. Incoming file, inet and pg reports add 8, 19 and 3
findings respectively. The complete IDs,
titles, report hashes and within-report order live in the
[inventory](audrey-application-impact-order-2026-10-15-expanded.json).
Git retains previous rankings. Later arrivals remain in the active goal and
need reconciliation before their blocks are changed.

Priority combines current application reach, frequency once reached, and
scaling, allocation or lock costs. It is prospective ordering, not a measured
cost share or acceptance of the audit's proposed fix. Cold and small genuine
costs remain included. None are moved to a backlog. Preserve previous
unresolved relative order within bands unless new reachability evidence changes
it. Dispatch the highest-impact independent boundaries concurrently in persistent
agent-pool slots; integration follows this priority subject to dependencies and
completed qualification. The integrator owns all build, test and timing leases.
No worker runs preflight. During comparative timing all workers stop builds,
tests and other CPU-heavy commands, and acknowledge the hold. Keep slot targets
warm between assignments; do not create a new worktree for each finding.

| Order | Report | Primary reach |
| ---: | --- | --- |
| 1 | dreamvm-sched | Scheduling, messages, receives and runtime continuations |
| 2 | dreamvm-interp | Calls, construction, receives, guards and ETS |
| 3 | dreamvm-process | Signals, owned sends, mailboxes and relationships |
| 4 | dreamvm-bif-inet | Process exit with sockets, packet payloads and socket observations |
| 5 | dreamvm-jit-cranelift | Admitted native entry/resume in the CLI composition |
| 6 | dreamvm-bif-traits | Shared result construction and boundary adaptation |
| 7 | rustler | Shared Rustler callback container encode/decode; serde is optional |
| 8 | dreamvm-nif-derive | Generated typed SDK encode operations at runtime |
| 9 | dreamvm-nif | Native container encoding and decoding |
| 10 | dreamvm-bif-maps | Ordinary map APIs and amplified enumeration |
| 11 | dreamvm-bif-lists | Ordinary list APIs and spine work |
| 12 | dreamvm-bif-file | Raw file reads/writes, directory replies and path ownership |
| 13 | dreamvm-persistent-term | Shared cache/config reads and mutation |
| 14 | dreamvm-bif-pg | Process group results and membership notifications |
| 15 | dreamvm-bif-crypto | Crypto/TLS leaves and streaming payloads |
| 16 | dreamvm-bif-jiffy | Service JSON encoding and decoding |
| 17 | dreamvm-bif-zstd | Optional compression payloads |
| 18 | dreamvm-bif-asn1 | Protocol/certificate encoding |
| 19 | dreamvm-bif-os-mon | Periodic host sampling |
| 20 | dreamvm-ir | Module preparation and loading |
| 21 | dreamvm-native-statepoint | Native planning and proof consumers |
| 22 | dreamvm-boot-image | Build/envelope work; production activation detached |
| 23 | dreamvm-acceptance | Load-driver and harness overhead within measurements |
| 24 | dreamvm-test | Test VM construction and toolchain path setup |
| 25 | xtask | Maintainer compilation, oracle and integrity commands |
| 26 | dreamvm-bif-macro | Attribute expansion during compilation |

Cross-report dispatch also considers individual amplification: inet F0008 joins
these leading scheduler candidates before cold scheduler work. Every process
exit currently visits all modern sockets, even for an unrelated PID. Qualify
controller and noncontroller requestor cleanup, FIFO promotion and ownership
transfer before selecting any association index. Measure its admission,
churn and memory costs alongside many-socket unrelated-process exits. A high
source operation count is a reason to investigate, not a measured gain.
File long-line scans and uncached read copying lead their report; PG retained
result duplication leads its smaller service-specific queue.

New slot sender capture F0293 leads: every BEAM drive captures the complete
HostOpSender before dequeue, even when no host effect runs. A private borrowed
capture source must retain exact directory/accounting authority; its lazy cell
and borrowed boundary need complete empty/compute and real effect/monitor
controls. ETS binding publication F0274 follows and removes a complete root
census that its noncollecting publication never uses, while preserving all execution exclusions
and lexical authority guards. That root proposal grants no unchecked heap access.
These larger hypotheses require measured positive-path and refusal controls.

Empty child-request sender
retention F0248 follows; this drain runs every 64th busy outer-loop slot and
always on idle/one-shot entries. These are independent hypotheses, not gains
inferred from a neighboring fix.

Named native sends F0256 join message ownership work. Running-root atom-table
lending F0267 belongs beside materialization consumers: its current whole-scope
mutable loan prevents a caller-only borrowing edit. Preserve complete roots,
native-owner exclusions and atom admission; compare the new atom-aware boundary
and its ordinary-call adapter. Port-write trap PID borrowing F0272 joins I/O.

Resident hashing F0233 has a constant high-bit fingerprint for ordinary
sequential PIDs. Source confirms H1 still distributes adjacent IDs, so this
is not a clustering claim. Dense successful lookups can already find their
ideal bucket immediately; a final mixing step adds arithmetic and changes placement.
Its net application benefit is less certain than direct ownership removal,
so it follows the root-map scaling work rather than jumping ahead merely
because resident lookups are frequent. Include success/miss/stale/churn and
pointer-width controls; do not accept fingerprint entropy as timing evidence.

Scheduler root-map validation F0216 joins instruction preparation: actual
producers supply increasing ordinal arrays, while the canonical constructor
searches every preceding prefix. The proposed increasing-prefix shortcut adds
a branch and needs small/unordered/error-precedence controls. It does not
remove backing storage or qualify a new root authority. Trap-existence short-circuiting joins idle I/O/parking queries, not every slot.
Port DOWN identity borrowing joins I/O; native child output/worker ownership joins lifecycle;
scheduler-online acknowledgements remain infrequent control work. Process-close
eval-runner scans scale with the active eval population and belong beside
other teardown fanout, followed by the untraced-close PID retain. Child receipt
activation ownership belongs to lifecycle; its autoload candidate counterpart
stays in loading. Owner-exit duplicate validation and monitored-spawn reference
transfer remain lifecycle work; the singleton materialization metadata proposal
remains a migration/custody trade.

Schedule capture F0257 is conditional on schedule tracing: both actual callers
check effective trace flags before constructing its source. Ordinary disabled
tracing is not charged with this lower capture's clones. Receive-route filtering
F0265, rootless Port scratch F0258, existing seq-token defaults F0269 and profile
front ownership F0247 stay conditional on their real trace/profile operations.
Prepared-send cursor F0270 helps later trace retries but adds transfer/state work;
qualify zero/one-route sends and type size before accepting it. IP trace command
recovery F0251 remains opt-in Port work. New introspection scalar/list scratch
F0261/F0260 belongs to requested process-info calls, not every instruction.
Backtrace, emulator-report and loader-text work follows as diagnostics. Registry
borrowing, native existence/join, fiber desires/monitor cleanup and long spawn-tag
paths remain lifecycle/entry work; no-callback NIF resource-domain retention
F0268 remains module initialization.

The bounded system-event FIFO is conditional on system tracing/profiling.
Custom-tracer descriptor lookup, argument-plan backing and completed-plan
retirement stay conditional on tracing. Exact-module trace enumeration is a
query, not every event. Code-status snapshots and mutex-held filesystem work,
metadata-path copies, activation retries and queue partitioning remain loading
or code-query work. Portable-batch duplicate checking and qualified boot-waiter
folds remain assembly/recovery work, with their original error order retained. Boot token/path/capacity changes, crashdump and break-menu
rendering follow, including process-owner classification and caller text.
Virtual-clock-only census work remains explicit override/tooling work. Observer cancellation is absent from ordinary production.
The five scheduler bands contain 41/58/60/37/78 entries in this snapshot.

New interpreter local-call owner borrowing, fitting-send target borrowing,
tuple coordinate reuse, fun-register reuse and UTF16 operand qualification join
ordinary calls and construction. ETS counter buffer transfer, result pins,
one-limb staging, predicate ownership and pending hash captures stay alongside
actual ETS operations. Immediate atom equality serves yielding list searches.
System-info/module-info owner work is requested introspection; Rustler terminal
encoding serves actual callbacks. Scoped native term directory lookup belongs
to admitted default-off term-control execution, not ordinary dispatch. Trace
literal/route work remains conditional. Loader paths, dispatch publication,
virtual-file answers, shutdown and observer counters remain later.

The CLI explicitly depends on the Cranelift backend and installs its runtime
native service. Its admitted default native entry/resume scan and cold-entry
scratch precede default-off scoped term-control work and artifact compilation.
The low-level VM facade alone has no production Cranelift dependency. Do not
apply native costs to every interpreted instruction or assume every embedding
installs that backend.

The new Rustler shim report precedes generated NIF derive encoding: its list
cursor and map construction are shared runtime callback consumers. Its order is
list-root traffic, duplicate-map hashing, common fixed-atom return arms, optional
serde byte/string copies, constructed-map queries, then explicit serialization.
Sorted-map lookup must keep the dominant wire-origin Bounded-map path linear.
Fixed-atom caching must prove the admission contract and cold/retained-state
trade; duplicate detection must preserve exact errors and ownership. These
ranking observations do not accept proposed fixes or encoding-effect order.

The NIF derive report describes generated runtime encoding, so it precedes
cold macro expansion. Static atom caching adds retained state and must be
measured. Sorting emission by field name must preserve encoder side effects
and error order; those are not assumed unobservable. The test constructor must
retain separate invalid-root diagnostics: a nonempty combined path does not
prove both roots valid. Acceptance TLS writes belong to the measurement
instrument; verify actual TLS/flush behavior before claiming transport savings.

XtTask repeated compiler/VM launches precede population-scaled archive/corpus
work and smaller repeated reads/formatting. Oracle batching must retain fixture
isolation and attribution; caches must bind every required source/toolchain
input. These tooling findings do not authorize a whole-suite sweep.

The next scheduler findings are F0293, F0274, F0248, F0292 and F0304.
Native Build/Owned metric capture F0292 follows its actual producers.
Native await reference projection F0273,
ETF admission Boolean F0290 and limited-host PID lending F0303 remain shared
boundary work. Nested-return reverse lookup F0304 and callback ancestry F0310
scale with actual nesting; preserve exact invocation and Rust-beyond-Fiber
priority rather than treating nesting as a simple stack proof.

Port sender lending F0297, omitted unused RECEIVE snapshots F0298 and disjoint
resident-deadline native-owner scans F0294 join I/O work. Required admission,
traces and actual Bare/Wrapped timer ownership remain. Node-monitor row removal
F0286 is unordered only within a node's subscription count, not recipient order.
Other new Port, lifecycle, sequential-trace, configuration and crash-report work
stays in its appropriate band; cold work is included without inventing a hot path.
Interpreter owner seeding F0085 is introspection/setup work, not opcode work.

Four IDs from the preceding inventory are absent from the captured live reports
(scheduler F0178/F0255, interpreter F0027/F0058). They are excluded from this
live-input inventory without claiming them as work completed by this campaign.
Every proposed fix still requires independent source verification and its owning
correctness or matched measurement controls. The ranking is not a speedup claim.

F0275 remains genuine cold public-IR work and is ranked after current ordinary
and loading/diagnostic consumers. Pinned OTP validates list/tuple source operands
as nonliteral; current lowering does not propagate register literals into them.
Ordinary maps:get/3 call interception also uses register operands, and maps:get/3
is not an OTP BIF for a valid Bif3/GcBif3 literal-default fixture. These facts
refute the earlier claim of ordinary BEAM frequency. They do not make the
branches dead: DreamModule instructions and portable module activation permit
supported constructed IR. Qualify that real public boundary when this finding
is reached; do not decline it for lacking a current OTP producer or benchmark
an invalid .beam surrogate. The unmeasured prototype remains source history,
not a measured rejection or completed finding.
